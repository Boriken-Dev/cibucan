# cibucan — API header

The core: flows, not media. A Guatiao kind any engine implements as steps over open forms, fixed-size units passed by
reference from pools, a pure planner of the cheapest chain, and a runner on threads. It names no medium, no way of
encoding one, no file type and no engine (`tests/flows.rs` holds a list of such words).
`unsafe` is in `src/raw.rs` alone. Feature `testing`: a pass-through step, a test queue, a mock device, counting
feeds and drains, the contract suite.

## Kinds

```rust
// kind "cibucan_converter"
pub trait Step: Send + Sync {
    fn edges(&self) -> Result<Edges, ProviderError>;                                  // what it can do here, now
    fn open(&self, open: Open, signal: Object<dyn Signal>) -> Result<Object<dyn Run>, ProviderError>;
    fn notices(&self) -> Result<Vec<Notice>, ProviderError> { Ok(vec![]) }
    fn options(&self) -> Result<Value, ProviderError> { Ok(Value::null()) }           // its options' schema
}
// object kind "cibucan_run": every slot answers at once, none waits
pub trait Run: Send {
    fn poll(&mut self) -> Result<u32, ProviderError>;                                 // readiness bits
    fn offer(&mut self, input: u32, units: &mut [u8]) -> Result<u64, ProviderError>;  // takes from the front
    fn pull(&mut self, output: u32, units: &mut [u8]) -> Result<u64, ProviderError>;  // fills empty and lent slots
    fn end(&mut self, input: u32) -> Result<(), ProviderError>;
    fn outputs(&mut self) -> Result<u32, ProviderError>;                              // grows for a repeating output
    fn describe(&mut self, output: u32) -> Result<Map, ProviderError>;
    fn progress(&mut self) -> Result<Progress, ProviderError>;
    fn cancel(&mut self) -> Result<(), ProviderError>;
}
// object kind "cibucan_signal"
pub trait Signal: Send + Sync { fn wake(&self); }                                     // any thread, never waits
pub mod readiness { OUTPUT = 1, ROOM = 2, ENDED = 4, CHANGED = 8 }
pub mod moved { ENDED = 1 << 32, CHANGED = 1 << 33, FULL = 1 << 34, count(answer) -> u32 }
pub const PREFIX: &str = "cibucan"; pub const BYTES: &str = "bytes"; pub const KINDS: &[Describe];
```

`offer` and `pull` answer the count of units moved in the low 32 bits and `moved` bits above. A unit slot is the bytes
of an array of `RawUnit`s; a slot whose owner is null is empty. Calling those two slots with bytes that are not real
units forges units (the kind's documented hazard): from Rust, `RunHandle` is the safe way in.

## Models (setup only, never per unit)

- `Described { form, description: Map }`, `new(form)`, `with(property, value)`, `property(name)`.
- `Limit { property, compare, value }`: `at_most`, `at_least`, `exactly`, `one_of`; `holds(&Map)` (a property the
  description lacks does not hold), `holds_for(&Value)`, `apply(&mut Map)`. `compare::{AT_MOST, AT_LEAST, EXACTLY,
  ONE_OF, ALL}`. Numbers compare by value, text by bytes.
- `Edge { name, takes: Vec<Input>, gives: Vec<Output>, needs: Vec<Need>, cost: Cost, lossy, seek, streams, joins }`.
- `Input { forms, accepts: Vec<Limit>, on: Vec<String> }` (`of`, `accepting`, `takes`); `Output { form, sets: Map,
  keeps: Option<u32>, obeys: Vec<Obeys>, on: Option<String>, repeats, shares }` (`of`, `setting`, `keeping`,
  `obeying`, `sharing`);
  `Obeys { property, compare: Vec<String> }`.
- `Need { kind, name, amount, met = true }`, `need::{PROGRAM, LIBRARY, DEVICE, MEMORY, DISK}`;
  `Cost { per_unit, setup, latency_ms }`, `total()`; `seek::{NONE, BY_INPUT, BY_POSITION}`.
- `Edges { step, edges, why }`; `Open { edges: Vec<String>, inputs: Vec<Described>, holds: Vec<Vec<Limit>>, from,
  options }`; `Progress { taken, given, position, end }`; `Notice { component, version, license, text }`.
- `model::bytes::{TYPE, LENGTH}`: the properties of the core's own form, `bytes`.

## Units (`unit`)

- `RawUnit` (`repr(C)`, 256 bytes = four 64-byte cache lines, valid for any bit pattern): `parts: [Part; 4]` (0),
  `start: i64` (160), `length: u64`, `order: i64` (176), `flags` (184), `part_count`, `buffer`, `surface` (192),
  `fence_kind`, `fence`, `detail: *const u8` (208), `detail_len`, `owner: *const OwnerTable` (224), `ctx`, `token`,
  `reserved2`. `Part { ptr, offset, len, capacity, stride }`. `OwnerTable { size, release, ready, share }` (32 bytes).
- `order`: the position a unit is handled by when it travels in another order than it is placed; equal to `start`
  otherwise. `start` wins for where it sits, is cut and placed; `order` for the order units are handed on in.
- `detail`: bytes laid out as the flow's description names (a fixed `repr(C)` layout the form's owner declares), held
  by the unit's owner, null when none. The core never reads it.
- `Unit`: move-only, released on drop. `start`, `length`, `order`, `flags`, `set_place` (sets `order` to `start`),
  `set_order`, `set_flags` (keeps `WRITABLE` and `LENT`), `mark_filled`, `parts`, `buffer`, `bytes(at)`,
  `bytes_mut(at)` (writable memory only), `detail`, `detail_mut` (writable only), `set_len`, `set_stride`, `ready()`
  (1, 0, negative; never sleeps), `share(&mut self) -> Option<Unit>` (another read-only unit on the same buffers,
  each given back by itself; this one stops being writable), `copy()` (memory only; allocates), `into_raw`;
  `unsafe owned_by`, `unsafe from_raw`.
- `Owner` (Rust owners: `release`, `ready`, `share`); `Pool::{new, with_return, with_detail, take, out, count, size,
  share}` (a pool's units share: the buffer goes back with the last); `unit_of_vec(Vec<u8>)` (shares);
  `unit_of_handle(&Arc<O>, buffer, &[Part], surface, token)` (shares when `O` does).
- `Slots::{new, put, take, compact, filled, is_empty, is_full, capacity, as_bytes_mut}`; `Batch::{of, take, put,
  put_at, take_lent, is_filled, capacity}`, `unsafe Batch::from_bytes`.
- `flags::{BEGINS, GAP, LAST, WRITABLE, LENT}`, `buffer::{MEMORY, FILE, SURFACE}`, `MAX_PARTS = 4`.

## Flows in Rust (`flow`)

`trait Flow` (`poll`, `offer(&mut Batch)`, `pull(&mut Batch)`, `end`, `outputs`, `describe`, `progress`, `cancel`);
`into_run(flow) -> Object<dyn Run>`; `RunHandle::{new, poll, offer(&mut Slots), pull(&mut Slots), end, outputs,
describe, progress, cancel}` answering `Moved { count, ended, changed, full }`; `signal(fn)`, `no_signal()`.

## Planner (`plan`)

`plan(&Request) -> Result<Plan, NoWay>`. `Request { have, want: Vec<Want>, steps: Vec<Edges>, allow, leaving = 1.0,
most }`, `Want { form, limits, on }` (`of`, `holding`). `Plan { stages, outputs: Vec<Source>, cost }`, `Stage { step,
edges, joined, inputs: Vec<Source>, holds, gives }`, `Source { stage: Option<u32>, at }`, `NoWay { reasons }`,
`MOST = 4096`. Pure; an edge needing a program only when `allow` names `program`; an unmet need never. `Plan::tees:
Vec<Tee { source, takers, copies }>`: a flow taken by several; `copies` unless its edge's output `shares` (a flow
there is is planned as copied); a flow on a surface that does not share is never fed to several (no way).

## Runner (`run`)

`Chain::{new(Options), feed, stage(run, inputs, waker), drain(source, drain, output), drain_rest(stage, drain),
of_plan(plan, have, steps, feeds, options), start}`; `Running::{cancel, wait -> Ended}` (drop cancels);
`Ended::{Finished, Cancelled, Failed { stage, error, again }, ReaderGone}`; `Options { depth = 8, batch = 8, live }`.
One source given to several (stages or drains) is a tee: each taker has its own queue of `depth` and its own unit,
shared, or copied when the owner cannot share (memory only; else the chain fails);
`trait Feed { feed(&mut Slots, &Waker) -> Result<bool> }`, `trait Drain { take(output, Unit) -> Result<(), Gone>; end }`;
`Waker::{new, wake, generation, wait, signal}`.

## Errors

`error::{unsupported, not_found, bad_value, busy, gone, internal, is_unsupported, is_busy, may_help_again}`.

## Choices made for a second language

- A batch is bytes over an array of fixed records, not a list of values: a C or Dart caller fills an array it owns and
  makes one call; nothing is converted per unit.
- An answer's count and flags share one `u64`, so `offer` and `pull` need no out-structure across the boundary.
- A run never waits: a caller in any language waits on its own primitive, woken by the `Signal` it handed in.
- Owner tables carry `size`, so an older owner is read only as far as it declared (`share` is read only from a
  table of 32 bytes or more).
- `share` writes into a record the caller owns and answers a status, rather than answering a record: no returned
  struct by value crosses, which every second language calls the same way.
- `order` is a field of its own, not a flag saying `start` is the order, so a reader never branches on it.

## Gotchas

- `Batch::from_bytes` trusts that filled slots are units: the kind's contract between both sides. A Rust caller
  passing bytes it did not get from `Slots` to a run's raw slot breaks that contract.
- A `Unit` dropped is given back: to hand one to another language, `into_raw` it.
- Regenerate `include/cibucan.kinds.json` with `CIBUCAN_WRITE_KINDS=1 cargo test -p cibucan --features testing --test
  flows`; the kinds' hashes are pinned in the same test.
- `src/raw.rs` is checked under Miri: `cargo +nightly miri test -p cibucan --lib --features testing` (and
  `-p cibucan-text --lib`, which runs a chain through the kind's table on the runner's threads). A block of memory a
  unit points into is held as a raw pointer from `Box::into_raw`, never as a `Box`: moving a `Box` would invalidate
  the unit's pointer.
- `Unit::from_raw` must not use `bool::then_some`: its argument is built first, and an empty record built as a `Unit`
  would be released when dropped.
