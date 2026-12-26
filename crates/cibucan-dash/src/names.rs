//! What each name is: the outlet's answer.

use alloc::string::{String, ToString};

use cibucan::error;
use cibucan::guatiao::Provider;
use cibucan::guatiao::library::{Object, ProviderError};
use cibucan::outlet::{Answer, Asked, Item, Listing, Outlet, OutletInfo, Pieces};
use cibucan_media::outlets::{self, Cuts, File, essence, extension, folder, read_file};

use crate::lists::{manifest, named};
use crate::{ENTRY, FORMAT, TAKES};

/// The DASH outlet. It keeps nothing: every answer comes from the listing it is lent.
#[derive(Debug, Default, Provider)]
#[provider(Outlet, crate = ::cibucan::guatiao, id = "cibucan_dash", name = "DASH")]
pub struct DashOutlet;

/// What the piece `number` of `rendition` is.
fn piece(item: &Item, pieces: &Pieces, rendition: String, number: u64) -> Answer {
    let listed = pieces.pieces.iter().any(|p| p.number == number);
    // A player that counts, or asks ahead for a piece served as it is made, knows of pieces that are not listed yet.
    let next = if item.live && !pieces.ended {
        let after = pieces.pieces.last().map(|p| p.number.saturating_add(1));
        after.or(pieces.making.as_ref().map(|making| making.number))
    } else {
        None
    };
    let answer = |rendition| Answer::Piece {
        rendition,
        piece: number,
        part: None,
    };
    let parts = pieces.part_ms.is_some();
    match next {
        _ if listed => answer(rendition),
        Some(next) if number == next && parts => answer(rendition),
        Some(next) if number == next && pieces.even_ms.is_some() => Answer::Later {
            rendition,
            piece: number,
            part: None,
        },
        Some(next) if number == next.saturating_add(1) && parts => answer(rendition),
        _ => Answer::Missing,
    }
}

impl Outlet for DashOutlet {
    fn describe(&self) -> Result<OutletInfo, ProviderError> {
        Ok(OutletInfo {
            id: "cibucan_dash".to_string(),
            title: "DASH".to_string(),
            format: FORMAT.to_string(),
            also: Vec::new(),
            entry: ENTRY.to_string(),
            takes: TAKES.map(ToString::to_string).to_vec(),
            live: true,
            whole: true,
            options: None,
        })
    }

    fn answer(
        &self,
        mut listing: Object<dyn Listing>,
        asked: Asked,
    ) -> Result<Answer, ProviderError> {
        if let Some(option) = asked.options.iter().next() {
            return Err(error::bad_value(option.key()));
        }
        let item = listing.item()?;
        let listed = named(&item)?;
        if asked.name == ENTRY {
            let mut cuts = Cuts::new();
            for rendition in &listed {
                cuts.insert(rendition.id.clone(), listing.pieces(&rendition.id)?);
            }
            return Ok(Answer::Text {
                format: FORMAT.to_string(),
                body: manifest(&item, &cuts)?,
                keep_ms: 0,
            });
        }
        let Some((of, file)) = outlets::split(&asked.name) else {
            return Ok(Answer::Missing);
        };
        let Some(rendition) = listed.iter().find(|r| folder(&r.id) == of) else {
            return Ok(Answer::Missing);
        };
        let Some(extension) = extension(&essence(&rendition.format)) else {
            return Ok(Answer::Missing);
        };
        let id = rendition.id.clone();
        Ok(match read_file(file, extension) {
            Some(File::Start) => Answer::Start { rendition: id },
            Some(File::Piece(number)) => piece(&item, &listing.pieces(&id)?, id, number),
            // A part is no name of this list's: a piece is served as it is made instead.
            Some(File::Part(..)) | None => Answer::Missing,
        })
    }
}
