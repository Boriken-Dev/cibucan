//! A session on a device: one thread that owns the connection and the host's events.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use cibucan::error;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::receivers::{
    Command, Failure, FailureCause, Media, Remote, RemoteEvents, RemoteState,
};
use cibucan_cast::channel::{
    CONNECTION, Channel, DISCOVERY, Error, HEARTBEAT, MEDIA, PLATFORM, Packet, RECEIVER,
};
use cibucan_cast::coqui_sslcontext::Tls;
use cibucan_cast::message::{
    DEFAULT_MEDIA_RECEIVER, DeviceInfo, MediaStatus, Reply, Request, Volume,
};

use crate::address::Address;
use crate::device::normal_id;
use crate::load::{self, Load, seconds};
use crate::registry::{Registry, lock};
use crate::state::{Loaded, Observed, without_place};

/// How long a step of the thread waits on the socket before it looks at its calls.
const TICK: Duration = Duration::from_millis(20);
/// The longest wait between two tries at a device that is away.
const RETRY_MOST: Duration = Duration::from_secs(30);
/// The wait before a receiver that did not start is asked again.
const LAUNCH_AGAIN: Duration = Duration::from_secs(2);
/// How often a receiver just started is asked for its media until it answers.
const READY_EVERY: Duration = Duration::from_secs(1);
/// How long a load may go without a word before it is sent once more.
const LOAD_WORD: Duration = Duration::from_secs(5);
/// How often the place of an item is asked for: a device does not tell it while nothing else changes.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// The answers to looks that are told apart from the answers to other requests.
const LOOKS: usize = 8;
/// How long after a seek's answer the place is looked at, and how far off it may then be.
const SOUGHT_AFTER: Duration = Duration::from_secs(1);
const SOUGHT_SLACK_MS: u64 = 1_500;

/// The waits of a session.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    pub answer: Duration,
    pub load: Duration,
    pub ping: Duration,
    pub silence: Duration,
    pub give_up: Duration,
}

/// What `state` answers, kept by the thread.
enum View {
    Here(Box<RemoteState>),
    Away,
    Over,
}

enum Call {
    Load(Box<Media>),
    Command(Command),
    Leave(bool),
}

type Done = SyncSender<Result<(), ProviderError>>;

/// Over a channel just made, asks who is there. Nothing else is said to it, so it may be anybody.
pub(crate) fn who(channel: &mut Channel, deadline: Instant) -> Result<DeviceInfo, Error> {
    let connect = Request::Connect.body(None);
    channel.send(CONNECTION, PLATFORM, &connect, deadline)?;
    let ask = Request::GetDeviceInfo.body(Some(1));
    channel.send(DISCOVERY, PLATFORM, &ask, deadline)?;
    loop {
        let packet = channel.receive(deadline)?;
        match packet.body.as_ref().and_then(Reply::read) {
            Some((_, Reply::DeviceInfo(info))) => return Ok(info),
            Some((_, Reply::Invalid | Reply::Close)) => return Err(Error::Message),
            _ => {}
        }
    }
}

/// The host's end of a session.
pub(crate) struct Session {
    calls: Option<mpsc::Sender<(Call, Done)>>,
    view: Arc<Mutex<View>>,
    worker: Option<JoinHandle<()>>,
    worker_id: ThreadId,
}

/// Connects to the device and hands back the session once it said what it is doing.
pub(crate) fn open(
    tls: Arc<Tls>,
    registry: Arc<Registry>,
    id: &str,
    timing: Timing,
    events: Object<dyn RemoteEvents>,
) -> Result<Session, ProviderError> {
    let view = Arc::new(Mutex::new(View::Away));
    let (calls, asked) = mpsc::channel::<(Call, Done)>();
    let (ready, connected) = mpsc::sync_channel(1);
    let first = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.subsec_micros())
        + 1;
    let mut worker = Worker {
        tls,
        registry,
        id: id.into(),
        timing,
        events,
        view: Arc::clone(&view),
        link: None,
        observed: Observed::default(),
        told: RemoteState::default(),
        quiet: true,
        first_request: first,
        next_request: first,
        load_request: None,
        unanswered: false,
        seek_behind: None,
        sought: None,
        looks: VecDeque::new(),
        looked: Instant::now(),
        addresses: Vec::new(),
        away_since: Instant::now(),
        retry_at: Instant::now(),
        backoff: Duration::ZERO,
    };
    let thread = thread::Builder::new()
        .name("cast-session".into())
        .spawn(move || {
            let result = worker.connect();
            let connected = result.is_ok();
            let _ = ready.send(result);
            if connected {
                worker.run(&asked);
            }
        })
        .map_err(|_| error::internal("no thread could be started"))?;
    let result = connected
        .recv()
        .unwrap_or_else(|_| Err(error::internal("the session ended as it began")));
    if let Err(failed) = result {
        let _ = thread.join();
        return Err(failed);
    }
    Ok(Session {
        calls: Some(calls),
        view,
        worker_id: thread.thread().id(),
        worker: Some(thread),
    })
}

fn ended() -> ProviderError {
    error::gone("the session ended")
}

impl Session {
    fn on_worker(&self) -> bool {
        thread::current().id() == self.worker_id
    }

    fn call(&mut self, call: Call) -> Result<(), ProviderError> {
        if self.on_worker() {
            return Err(error::busy(
                "a session cannot be called from its own events",
            ));
        }
        let calls = self.calls.as_ref().ok_or_else(ended)?;
        let (done, result) = mpsc::sync_channel(1);
        calls.send((call, done)).map_err(|_| ended())?;
        result.recv().map_err(|_| ended())?
    }

    /// Ends the thread, which leaves the device as it is.
    fn release(&mut self) {
        self.calls = None;
        if let Some(worker) = self.worker.take()
            && !self.on_worker()
        {
            let _ = worker.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.release();
    }
}

impl Remote for Session {
    fn load(&mut self, media: Media) -> Result<(), ProviderError> {
        media.validate()?;
        self.call(Call::Load(Box::new(media)))
    }

    fn next(&mut self, _: Media) -> Result<(), ProviderError> {
        Err(error::unsupported(
            "an item cannot be queued on this device",
        ))
    }

    fn command(&mut self, command: Command) -> Result<(), ProviderError> {
        self.call(Call::Command(command))
    }

    fn state(&mut self) -> Result<RemoteState, ProviderError> {
        if self.calls.is_none() {
            return Err(ended());
        }
        match &*lock(&self.view) {
            View::Here(state) => Ok((**state).clone()),
            View::Away => Err(error::busy("the device is away")),
            View::Over => Err(ended()),
        }
    }

    fn leave(&mut self, stop: bool) -> Result<(), ProviderError> {
        if self.calls.is_none() {
            return Ok(());
        }
        let result = if stop {
            self.call(Call::Leave(true))
        } else if self.on_worker() {
            Ok(())
        } else {
            // A thread that already ended has nothing to be told.
            let _ = self.call(Call::Leave(false));
            Ok(())
        };
        self.release();
        result
    }
}

struct Link {
    channel: Channel,
    /// The running application's endpoint, once a connection to it was opened.
    transport: Option<String>,
    /// The request for the media status of an application just joined.
    media_asked: Option<u32>,
    heard: Instant,
    pinged: Instant,
}

/// A seek behind the newest point, until the place shows that it held: a device may undo the first.
struct Sought {
    session: i64,
    place_ms: u64,
    since: Instant,
    step: Step,
}

enum Step {
    /// The seek was sent under this request.
    Sent(u32),
    /// It was answered; the place is looked at then.
    Look(Instant),
    /// The look was sent under this request.
    Looked(u32),
}

struct Worker {
    tls: Arc<Tls>,
    registry: Arc<Registry>,
    id: String,
    timing: Timing,
    events: Object<dyn RemoteEvents>,
    view: Arc<Mutex<View>>,
    link: Option<Link>,
    observed: Observed,
    /// The state last given to the events.
    told: RemoteState,
    /// While connecting, the state is kept and not yet told.
    quiet: bool,
    first_request: u32,
    next_request: u32,
    load_request: Option<u32>,
    /// A load was sent and the call gave up waiting for its answer.
    unanswered: bool,
    /// How far behind the newest point to go, once the device says where that is.
    seek_behind: Option<u64>,
    sought: Option<Sought>,
    /// The latest requests that only asked for the media status.
    looks: VecDeque<u32>,
    looked: Instant,
    /// Where the device was last known to be.
    addresses: Vec<Address>,
    away_since: Instant,
    retry_at: Instant,
    backoff: Duration,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// What a call answers when the link failed under it.
fn unanswered(failed: Error) -> ProviderError {
    match failed {
        Error::Timeout => error::busy("the device did not answer in time"),
        _ => error::busy("the connection to the device was lost"),
    }
}

impl Worker {
    fn run(&mut self, calls: &mpsc::Receiver<(Call, Done)>) {
        loop {
            let wait = if self.link.is_some() {
                Duration::ZERO
            } else {
                self.retry_at
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100))
            };
            match calls.recv_timeout(wait) {
                Ok((Call::Leave(stop), done)) => {
                    let result = self.leave(stop);
                    *lock(&self.view) = View::Over;
                    let _ = done.send(result);
                    return;
                }
                Ok((call, done)) => {
                    let result = match call {
                        Call::Load(media) => self.load(&media),
                        Call::Command(command) => self.command(command),
                        Call::Leave(_) => Ok(()),
                    };
                    let _ = done.send(result);
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if self.link.is_some() {
                if self.step().is_err() {
                    self.lost();
                }
            } else if Instant::now() >= self.retry_at && !self.reconnect() {
                break;
            }
        }
        let _ = self.leave(false);
        *lock(&self.view) = View::Over;
    }

    fn connect(&mut self) -> Result<(), ProviderError> {
        let known = self.registry.addresses(&self.id);
        if !known.is_empty() {
            self.addresses = known;
        }
        let mut failed = error::not_found("no receiver with that id");
        for address in self.addresses.clone() {
            let deadline = Instant::now() + self.timing.answer;
            let sockets = match address.resolve(deadline) {
                Ok(sockets) => sockets,
                Err(why) => {
                    failed = why;
                    continue;
                }
            };
            for socket in sockets {
                let deadline = Instant::now() + self.timing.answer;
                let joined = Channel::connect(&self.tls, socket, deadline)
                    .and_then(|channel| self.join(channel, deadline));
                match joined {
                    Ok(true) => {
                        self.settle();
                        return Ok(());
                    }
                    // Another device has the address now.
                    Ok(false) => {}
                    Err(_) => {
                        self.link = None;
                        failed = error::not_found("the device does not answer");
                    }
                }
            }
        }
        Err(failed)
    }

    /// Over a new channel, asks the device what it is doing, once it said it is the one asked for. `false` for
    /// another device.
    fn join(&mut self, mut channel: Channel, deadline: Instant) -> Result<bool, Error> {
        let there = who(&mut channel, deadline)?;
        if normal_id(&there.device_id).as_deref() != Some(self.id.as_str()) {
            return Ok(false);
        }
        let now = Instant::now();
        self.quiet = true;
        self.observed = Observed {
            loaded: self.observed.loaded.take(),
            changed_by_others: self.observed.changed_by_others,
            ..Observed::default()
        };
        self.link = Some(Link {
            channel,
            transport: None,
            media_asked: None,
            heard: now,
            pinged: now,
        });
        self.unanswered = false;
        let asked = self.ask(RECEIVER, PLATFORM, &Request::GetStatus)?;
        self.answer(asked)?;
        if let Some(asked) = self.link.as_mut().and_then(|link| link.media_asked.take()) {
            // An application that says nothing of its media is still a session with the device.
            match self.answer(asked) {
                Ok(_) | Err(Error::Timeout) => {}
                Err(failed) => return Err(failed),
            }
        }
        Ok(true)
    }

    fn send(
        &mut self,
        namespace: &str,
        destination: &str,
        request: &Request,
        id: Option<u32>,
    ) -> Result<(), Error> {
        let deadline = Instant::now() + self.timing.answer;
        let link = self.link.as_mut().ok_or(Error::Link)?;
        link.channel
            .send(namespace, destination, &request.body(id), deadline)
    }

    /// Sends a request that asks for an answer, and says which answer that will be.
    fn ask(&mut self, namespace: &str, destination: &str, request: &Request) -> Result<u32, Error> {
        let id = self.next_request;
        self.next_request = id.wrapping_add(1).max(1);
        self.send(namespace, destination, request, Some(id))?;
        Ok(id)
    }

    fn beat(&mut self) -> Result<(), Error> {
        let now = Instant::now();
        let link = self.link.as_mut().ok_or(Error::Link)?;
        if now.duration_since(link.heard) >= self.timing.silence {
            return Err(Error::Link);
        }
        if now.duration_since(link.pinged) >= self.timing.ping {
            link.pinged = now;
            self.send(HEARTBEAT, PLATFORM, &Request::Ping, None)?;
        }
        Ok(())
    }

    /// Takes messages until `done` answers, keeping the heartbeat, for at most `patience`.
    fn until<T>(
        &mut self,
        patience: Duration,
        mut done: impl FnMut(&Self, u32, &Reply) -> Option<T>,
    ) -> Result<T, Error> {
        let deadline = Instant::now() + patience;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::Timeout);
            }
            self.beat()?;
            let link = self.link.as_mut().ok_or(Error::Link)?;
            match link.channel.receive(deadline.min(now + TICK)) {
                Ok(packet) => {
                    if let Some((id, reply)) = self.take(packet)?
                        && let Some(done) = done(self, id, &reply)
                    {
                        return Ok(done);
                    }
                }
                Err(Error::Timeout) => {}
                Err(failed) => return Err(failed),
            }
        }
    }

    fn answer(&mut self, asked: u32) -> Result<Reply, Error> {
        self.until(self.timing.answer, |_, id, reply| {
            (id == asked).then(|| reply.clone())
        })
    }

    fn step(&mut self) -> Result<(), Error> {
        self.beat()?;
        let link = self.link.as_mut().ok_or(Error::Link)?;
        match link.channel.receive(Instant::now() + TICK) {
            Ok(packet) => {
                self.take(packet)?;
            }
            Err(Error::Timeout) => {}
            Err(failed) => return Err(failed),
        }
        self.seek_if_due()?;
        self.look_if_due()
    }

    /// Asks the running application for its media status, without waiting for it.
    fn look(&mut self) -> Result<Option<u32>, Error> {
        let Some(transport) = self.link.as_ref().and_then(|link| link.transport.clone()) else {
            return Ok(None);
        };
        self.looked = Instant::now();
        let asked = self.ask(MEDIA, &transport, &Request::GetStatus)?;
        if self.looks.len() == LOOKS {
            self.looks.pop_front();
        }
        self.looks.push_back(asked);
        Ok(Some(asked))
    }

    fn look_if_due(&mut self) -> Result<(), Error> {
        let now = Instant::now();
        if let Some(Sought {
            step: Step::Look(at),
            ..
        }) = &self.sought
            && *at <= now
        {
            let asked = self.look()?;
            match (asked, self.sought.as_mut()) {
                (Some(asked), Some(sought)) => sought.step = Step::Looked(asked),
                _ => self.sought = None,
            }
        } else if self.observed.item_on() && now.duration_since(self.looked) >= LOOK_EVERY {
            self.look()?;
        }
        Ok(())
    }

    /// Takes a media status as far as a seek behind the newest point waits for one.
    fn sought_answer(&mut self, id: u32) -> Result<(), Error> {
        let Some(sought) = self.sought.as_mut() else {
            return Ok(());
        };
        match sought.step {
            Step::Sent(asked) if asked == id => {
                sought.step = Step::Look(Instant::now() + SOUGHT_AFTER);
            }
            Step::Looked(asked) if asked == id => {
                let (session, place_ms) = (sought.session, sought.place_ms);
                // An item that plays has moved on meanwhile.
                let moved = sought.since.elapsed().as_millis() as u64;
                let held = place_ms.saturating_sub(SOUGHT_SLACK_MS)
                    ..=place_ms.saturating_add(moved + SOUGHT_SLACK_MS);
                self.sought = None;
                let now = self.observed.session.as_ref();
                let at = now.filter(|s| s.id == session).and_then(|s| s.at);
                let transport = self.link.as_ref().and_then(|link| link.transport.clone());
                if let (Some((at, _)), Some(transport)) = (at, transport)
                    && !held.contains(&at)
                {
                    let again = Request::Seek {
                        media_session_id: session,
                        current_time: seconds(place_ms),
                    };
                    self.ask(MEDIA, &transport, &again)?;
                    self.look()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn seek_if_due(&mut self) -> Result<(), Error> {
        let Some(behind) = self.seek_behind else {
            return Ok(());
        };
        let Some(transport) = self.link.as_ref().and_then(|link| link.transport.clone()) else {
            return Ok(());
        };
        let Some(session) = &self.observed.session else {
            return Ok(());
        };
        let Some((start, end)) = session.live_range else {
            return Ok(());
        };
        if self.observed.loading {
            return Ok(());
        }
        let (session, place_ms) = (session.id, end.saturating_sub(behind).max(start));
        let request = Request::Seek {
            media_session_id: session,
            current_time: seconds(place_ms),
        };
        self.seek_behind = None;
        let asked = self.ask(MEDIA, &transport, &request)?;
        self.sought = Some(Sought {
            session,
            place_ms,
            since: Instant::now(),
            step: Step::Sent(asked),
        });
        Ok(())
    }

    /// Takes one message in, and answers what it replies to.
    fn take(&mut self, packet: Packet) -> Result<Option<(u32, Reply)>, Error> {
        let link = self.link.as_mut().ok_or(Error::Link)?;
        link.heard = Instant::now();
        if packet.destination != "*" && packet.destination != link.channel.sender() {
            return Ok(None);
        }
        let Some((id, reply)) = packet.body.as_ref().and_then(Reply::read) else {
            return Ok(None);
        };
        let sent_here = id >= self.first_request && id < self.next_request;
        let ours = sent_here && !self.looks.contains(&id);
        let theirs = id != 0 && !sent_here;
        let from_platform = packet.source == PLATFORM;
        let from_app = link.transport.as_deref() == Some(packet.source.as_str());
        match (packet.namespace.as_str(), &reply) {
            (HEARTBEAT, Reply::Ping) => {
                self.send(HEARTBEAT, &packet.source, &Request::Pong, None)?;
            }
            (CONNECTION, Reply::Close) if from_platform => return Err(Error::Link),
            (CONNECTION, Reply::Close) if from_app => {
                link.transport = None;
                self.observed.app = None;
                self.observed.session = None;
            }
            (RECEIVER, Reply::ReceiverStatus(status)) if from_platform => {
                self.observed.level(status.volume.clone(), theirs);
                let app = status
                    .applications
                    .iter()
                    .find(|app| !app.is_idle_screen && !app.transport_id.is_empty());
                self.follow(app.cloned(), theirs)?;
            }
            (MEDIA, Reply::MediaStatus(statuses)) if from_app => {
                self.answered(Some(id) == self.load_request, statuses);
                self.observed
                    .media(statuses.clone(), theirs, ours, unix_ms());
                if theirs {
                    self.sought = None;
                }
                self.sought_answer(id)?;
            }
            (MEDIA, Reply::LoadFailed(code)) if from_app && Some(id) == self.load_request => {
                self.refused(load::failure(*code, true, self.loaded_format()));
                self.waited();
            }
            (MEDIA, Reply::Error(code)) if from_app && self.load_request.is_some() => {
                self.refused(load::failure(*code, false, self.loaded_format()));
                self.waited();
            }
            (MEDIA, Reply::LoadCancelled | Reply::Invalid)
                if from_app && Some(id) == self.load_request =>
            {
                self.waited();
            }
            _ => {}
        }
        self.publish();
        Ok(Some((id, reply)))
    }

    /// A media status, which may be the answer to the load: it ties what was loaded to its media session, and
    /// ends a wait the call gave up on.
    fn answered(&mut self, to_load: bool, statuses: &[MediaStatus]) {
        let Some(status) = statuses.first() else {
            return;
        };
        // The item that was replaced says goodbye under the same request.
        if to_load
            && status.idle_reason.is_none()
            && let Some(loaded) = self.observed.loaded.as_mut()
        {
            loaded.session = Some(status.media_session_id);
        }
        let going = matches!(
            status.player_state.as_str(),
            "PLAYING" | "PAUSED" | "BUFFERING"
        );
        let gave_up = status.idle_reason.as_deref() == Some("ERROR")
            && Some(status.media_session_id) > self.observed.replaced;
        if to_load || going || gave_up {
            self.waited();
        }
    }

    /// The device said what became of a load nobody waits for.
    fn waited(&mut self) {
        if self.unanswered {
            self.unanswered = false;
            self.observed.loading = false;
        }
    }

    fn loaded_format(&self) -> Option<&str> {
        self.observed.loaded.as_ref().map(|l| l.format.as_str())
    }

    fn refused(&mut self, failure: Failure) {
        // The more exact of two words about one failure is kept.
        let known = self.observed.failed.as_ref();
        if known.is_none_or(|known| known.why == load::unknown()) {
            self.observed.failed = Some(failure);
        }
        self.seek_behind = None;
    }

    /// Joins the application that runs now, where it is another than before.
    fn follow(
        &mut self,
        app: Option<cibucan_cast::message::Application>,
        theirs: bool,
    ) -> Result<(), Error> {
        let link = self.link.as_mut().ok_or(Error::Link)?;
        let before = link.transport.clone();
        let speaks_media = app.as_ref().is_some_and(|app| {
            app.app_id == DEFAULT_MEDIA_RECEIVER
                || app.namespaces.iter().any(|spoken| spoken.name == MEDIA)
        });
        let now = app
            .as_ref()
            .filter(|_| speaks_media)
            .map(|app| app.transport_id.clone());
        self.observed.app = app;
        if now == before {
            return Ok(());
        }
        link.transport.clone_from(&now);
        self.observed.session = None;
        self.observed.newest = None;
        self.observed.replaced = None;
        // A media session's number means nothing in another run of an application.
        if before.is_some()
            && let Some(loaded) = self.observed.loaded.as_mut()
        {
            loaded.session = None;
        }
        self.waited();
        // Another application in place of ours makes our failure a thing of the past.
        if now.is_some() && !self.observed.loading {
            self.observed.failed = None;
        }
        if theirs {
            self.observed.changed_by_others = true;
        }
        if let Some(transport) = now {
            self.send(CONNECTION, &transport, &Request::Connect, None)?;
            let asked = self.look()?;
            if let Some(link) = self.link.as_mut() {
                link.media_asked = asked;
            }
        }
        Ok(())
    }

    /// Keeps the state as it is now, and tells the events of a change.
    fn publish(&mut self) {
        if self.quiet {
            return;
        }
        let state = self.observed.state();
        *lock(&self.view) = View::Here(Box::new(state.clone()));
        if without_place(&state) != without_place(&self.told) {
            self.told = state.clone();
            let _ = self.events.changed(state);
        }
    }

    /// Keeps the state found on connecting, which no event announces.
    fn settle(&mut self) {
        self.quiet = false;
        self.told = self.observed.state();
        *lock(&self.view) = View::Here(Box::new(self.told.clone()));
    }

    fn here(&self) -> Result<(), ProviderError> {
        if self.link.is_some() {
            Ok(())
        } else {
            Err(error::busy("the device is away"))
        }
    }

    fn load(&mut self, media: &Media) -> Result<(), ProviderError> {
        let item = load::load(media, unix_ms())?;
        self.here()?;
        self.observed.loaded = Some(Loaded {
            content_id: item.information.content_id.clone(),
            format: item.information.content_type.clone(),
            title: media.title.clone(),
            live: media.live,
            id: media.id.clone(),
            session: None,
        });
        self.observed.replaced = self.observed.newest;
        self.observed.failed = None;
        self.unanswered = false;
        self.observed.changed_by_others = false;
        self.observed.loading = true;
        self.load_request = None;
        self.seek_behind = None;
        self.sought = None;
        self.publish();
        let behind = item.behind_ms;
        self.observed.commanding = true;
        let result = self.start(item);
        self.observed.commanding = false;
        // The device may still be fetching the item: it stands as loading until the device says more.
        if result == Err(Error::Timeout) && self.load_request.is_some() {
            self.unanswered = true;
            self.seek_behind = behind;
            return Err(unanswered(Error::Timeout));
        }
        self.observed.loading = false;
        let result = match result {
            Ok(()) => match &self.observed.failed {
                Some(failure) => Err(load::refusal(failure)),
                None => {
                    self.seek_behind = behind;
                    Ok(())
                }
            },
            Err(failed) => {
                if self.observed.failed.is_none() {
                    self.observed.failed = Some(Failure {
                        why: load::unknown(),
                        reason: "the item was not loaded".to_string(),
                        format: self.loaded_format().map(ToString::to_string),
                    });
                }
                match failed {
                    Error::Timeout => Err(unanswered(failed)),
                    _ => {
                        self.lost();
                        return Err(unanswered(failed));
                    }
                }
            }
        };
        self.publish();
        result
    }

    /// Waits until a receiver just started answers for its media: a load sent before that can be lost. One that
    /// never does is sent the load all the same.
    fn ready(&mut self) -> Result<(), Error> {
        let patience = Instant::now() + self.timing.answer;
        while Instant::now() < patience {
            self.look()?;
            let answered = self.until(READY_EVERY, |worker, id, reply| {
                let media = matches!(reply, Reply::MediaStatus(_));
                (media && worker.looks.contains(&id)).then_some(())
            });
            match answered {
                Ok(()) => break,
                Err(Error::Timeout) => {}
                Err(failed) => return Err(failed),
            }
        }
        Ok(())
    }

    /// Sends a load and takes the first word of it, within `patience`.
    fn send_load(
        &mut self,
        transport: &str,
        request: &Request,
        patience: Duration,
    ) -> Result<Reply, Error> {
        let asked = self.ask(MEDIA, transport, request)?;
        self.load_request = Some(asked);
        self.until(patience, |_, id, reply| {
            (id == asked).then(|| reply.clone())
        })
    }

    /// Starts the default media receiver where it does not run, and loads the item.
    fn start(&mut self, item: Load) -> Result<(), Error> {
        let running = |worker: &Self| {
            let app = worker.observed.app.as_ref();
            app.is_some_and(|app| app.app_id == DEFAULT_MEDIA_RECEIVER)
                && worker
                    .link
                    .as_ref()
                    .is_some_and(|link| link.transport.is_some())
        };
        if !running(self) {
            let launch = Request::Launch {
                app_id: DEFAULT_MEDIA_RECEIVER.to_string(),
            };
            let patience = Instant::now() + self.timing.answer * 3;
            let mut refusals = 0;
            loop {
                let asked = self.ask(RECEIVER, PLATFORM, &launch)?;
                let left = patience.saturating_duration_since(Instant::now());
                let started = self.until(left, |worker, id, reply| {
                    if running(worker) {
                        return Some(true);
                    }
                    let refused = matches!(reply, Reply::LaunchError | Reply::Invalid);
                    (id == asked && refused).then_some(false)
                })?;
                if started {
                    break;
                }
                refusals += 1;
                if refusals == 2 {
                    self.observed.failed = Some(Failure {
                        why: FailureCause::Refused,
                        reason: "the device did not start its media receiver".to_string(),
                        format: None,
                    });
                    return Ok(());
                }
                // A device just woken closes the receiver as its home screen comes up, and starts the next.
                match self.until(LAUNCH_AGAIN, |worker, _, _| running(worker).then_some(())) {
                    Ok(()) => break,
                    Err(Error::Timeout) => {}
                    Err(failed) => return Err(failed),
                }
            }
            self.ready()?;
        }
        let link = self.link.as_mut().ok_or(Error::Link)?;
        link.media_asked = None;
        let transport = link.transport.clone().ok_or(Error::Link)?;
        let request = Request::Load {
            media: item.information,
            autoplay: item.autoplay,
            current_time: item.current_time,
        };
        let first = LOAD_WORD.min(self.timing.load);
        let mut reply = self.send_load(&transport, &request, first);
        // A load can be lost on the way into a receiver, which then never says a word of it.
        if matches!(reply, Err(Error::Timeout)) && first < self.timing.load && running(self) {
            reply = self.send_load(&transport, &request, self.timing.load - first);
        }
        let reply = reply?;
        match reply {
            Reply::LoadCancelled | Reply::Invalid => {
                self.observed.failed = Some(Failure {
                    why: load::unknown(),
                    reason: "the device did not take the load".to_string(),
                    format: self.loaded_format().map(ToString::to_string),
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> Result<(), ProviderError> {
        self.here()?;
        let state = self.observed.state();
        if !state.can.contains(&command.action()) {
            return Err(error::unsupported("the command is unavailable"));
        }
        let transport = self.link.as_ref().and_then(|link| link.transport.clone());
        let session = self.observed.session.as_ref();
        let media = session.map(|session| session.id);
        let of_media = || media.ok_or_else(|| error::unsupported("nothing plays"));
        let seek = |ms: u64| -> Result<Request, ProviderError> {
            Ok(Request::Seek {
                media_session_id: of_media()?,
                current_time: seconds(ms),
            })
        };
        let request = match command {
            Command::Play => Request::Play {
                media_session_id: of_media()?,
            },
            Command::Pause => Request::Pause {
                media_session_id: of_media()?,
            },
            Command::Seek { ms } => seek(ms)?,
            Command::LiveEdge => {
                let end = state.live_range.as_ref().and_then(|range| range.end);
                seek(end.ok_or_else(|| error::unsupported("the live edge is unknown"))?)?
            }
            Command::Stop => Request::Stop {
                session_id: None,
                media_session_id: Some(of_media()?),
            },
            Command::Volume { level } => {
                if level > 1000 {
                    return Err(error::bad_value("volume must be in 0 through 1000"));
                }
                Request::SetVolume {
                    volume: Volume {
                        level: Some(f64::from(level) / 1000.0),
                        ..Volume::default()
                    },
                }
            }
            Command::Mute { muted } => Request::SetVolume {
                volume: Volume {
                    muted: Some(muted),
                    ..Volume::default()
                },
            },
            Command::Track { kind, id } => {
                let of_kind: Vec<i64> = state
                    .tracks
                    .iter()
                    .filter(|track| track.kind == kind)
                    .filter_map(|track| track.id.parse().ok())
                    .collect();
                let chosen = match id {
                    Some(id) => Some(
                        id.parse()
                            .ok()
                            .filter(|id| of_kind.contains(id))
                            .ok_or_else(|| error::not_found("no such track"))?,
                    ),
                    None => None,
                };
                let mut active = session.map_or_else(Vec::new, |s| s.active.clone());
                active.retain(|id| !of_kind.contains(id));
                active.extend(chosen);
                Request::EditTracksInfo {
                    media_session_id: of_media()?,
                    active_track_ids: active,
                }
            }
            _ => return Err(error::unsupported("the command is unknown")),
        };
        let moves = matches!(
            request,
            Request::Play { .. }
                | Request::Pause { .. }
                | Request::Seek { .. }
                | Request::Stop { .. }
        );
        // Such a command after the load ends the wait to seek behind the newest point.
        if moves {
            self.seek_behind = None;
            self.sought = None;
        }
        let device = matches!(request, Request::SetVolume { .. });
        let (namespace, destination) = if device {
            (RECEIVER, PLATFORM.to_string())
        } else {
            (
                MEDIA,
                transport.ok_or_else(|| error::unsupported("nothing plays"))?,
            )
        };
        self.observed.commanding = true;
        let reply = self
            .ask(namespace, &destination, &request)
            .and_then(|asked| self.answer(asked));
        self.observed.commanding = false;
        match reply {
            Ok(Reply::Invalid | Reply::LoadFailed(_) | Reply::Error(_)) => {
                Err(error::unsupported("the device would not do it"))
            }
            Ok(_) => {
                self.observed.changed_by_others = false;
                if moves && !matches!(request, Request::Stop { .. }) {
                    // Where it went is soonest known by asking. A link broken here fails the next step.
                    let _ = self.look();
                }
                self.publish();
                Ok(())
            }
            Err(failed) => {
                if failed != Error::Timeout {
                    self.lost();
                }
                Err(unanswered(failed))
            }
        }
    }

    /// Stops what plays when asked, and closes the connections.
    fn leave(&mut self, stop: bool) -> Result<(), ProviderError> {
        self.quiet = true;
        let result = if stop { self.stop() } else { Ok(()) };
        if let Some(transport) = self.link.as_ref().and_then(|link| link.transport.clone()) {
            let _ = self.send(CONNECTION, &transport, &Request::Close, None);
        }
        let _ = self.send(CONNECTION, PLATFORM, &Request::Close, None);
        self.link = None;
        result
    }

    fn stop(&mut self) -> Result<(), ProviderError> {
        self.here()?;
        let ours = self
            .observed
            .app
            .as_ref()
            .filter(|app| app.app_id == DEFAULT_MEDIA_RECEIVER)
            .map(|app| app.session_id.clone());
        let media = self.observed.session.as_ref().map(|session| session.id);
        let transport = self.link.as_ref().and_then(|link| link.transport.clone());
        let asked = if let Some(session_id) = ours {
            let request = Request::Stop {
                session_id: Some(session_id),
                media_session_id: None,
            };
            self.ask(RECEIVER, PLATFORM, &request)
        } else if let (Some(media), Some(transport)) = (media, transport) {
            let request = Request::Stop {
                session_id: None,
                media_session_id: Some(media),
            };
            self.ask(MEDIA, &transport, &request)
        } else {
            return Ok(());
        };
        match asked.and_then(|asked| self.answer(asked)) {
            Ok(Reply::Invalid) => Err(error::unsupported("the device would not stop")),
            Ok(_) => Ok(()),
            Err(failed) => Err(unanswered(failed)),
        }
    }

    fn lost(&mut self) {
        if self.link.take().is_none() {
            return;
        }
        *lock(&self.view) = View::Away;
        self.load_request = None;
        self.seek_behind = None;
        self.sought = None;
        self.observed.commanding = false;
        self.away_since = Instant::now();
        self.backoff = self.timing.ping.min(Duration::from_secs(1));
        self.retry_at = self.away_since + self.backoff;
        self.events.away("the device stopped answering");
    }

    /// Tries the device again. `false` when the session is over.
    fn reconnect(&mut self) -> bool {
        match self.connect() {
            Ok(()) => {
                let _ = self.events.back(self.told.clone());
                true
            }
            Err(_) => {
                let forgotten = self.registry.addresses(&self.id).is_empty();
                if forgotten || self.away_since.elapsed() >= self.timing.give_up {
                    *lock(&self.view) = View::Over;
                    self.events.gone("the device did not come back");
                    return false;
                }
                self.backoff = (self.backoff * 2).min(RETRY_MOST);
                self.retry_at = Instant::now() + self.backoff;
                true
            }
        }
    }
}
