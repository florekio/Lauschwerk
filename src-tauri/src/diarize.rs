//! Post-meeting speaker diarization of the app-audio recording.

use std::collections::BTreeMap;
use std::path::Path;

use transcribe_cpp::{DiarizeOptions, Model, SpeakerSegment};

use crate::capture::Source;
use crate::meeting::{Meeting, SPEAKER_OTHERS};

pub fn run(model_path: &Path, pcm: &[f32]) -> Result<Vec<SpeakerSegment>, String> {
    let model = Model::load(model_path).map_err(|e| format!("cannot load the speaker model: {e}"))?;
    let mut session = model.diarize_session().map_err(|e| e.to_string())?;
    session
        .run(pcm, &DiarizeOptions::default())
        .map_err(|e| format!("speaker detection failed: {e}"))
}

/// Labels every app-audio segment with the speaker who talks most during it.
/// Speakers are numbered in order of first appearance. Names the user already
/// gave are kept.
pub fn assign(meeting: &mut Meeting, turns: &[SpeakerSegment]) {
    let mut numbering: BTreeMap<i32, usize> = BTreeMap::new();
    for segment in meeting.segments.iter_mut().filter(|s| s.source == Source::App) {
        let mut overlap: BTreeMap<i32, i64> = BTreeMap::new();
        for turn in turns {
            let shared = turn.t1_ms.min(segment.end_ms as i64) - turn.t0_ms.max(segment.start_ms as i64);
            if shared > 0 {
                *overlap.entry(turn.speaker_id).or_default() += shared;
            }
        }
        let Some((&speaker, _)) = overlap.iter().max_by_key(|(_, shared)| **shared) else {
            segment.speaker = SPEAKER_OTHERS.to_string();
            continue;
        };
        let next = numbering.len() + 1;
        let number = *numbering.entry(speaker).or_insert(next);
        segment.speaker = format!("s{number}");
    }
    for number in numbering.values() {
        meeting
            .speakers
            .entry(format!("s{number}"))
            .or_insert_with(|| format!("Speaker {number}"));
    }
    meeting.diarized = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting::Segment;

    fn turn(speaker_id: i32, t0_ms: i64, t1_ms: i64) -> SpeakerSegment {
        let mut turn = SpeakerSegment::default();
        turn.speaker_id = speaker_id;
        turn.t0_ms = t0_ms;
        turn.t1_ms = t1_ms;
        turn
    }

    fn segment(id: u64, source: Source, start_ms: u64, end_ms: u64) -> Segment {
        Segment { id, source, start_ms, end_ms, text: "x".into(), speaker: "others".into() }
    }

    #[test]
    fn assigns_dominant_speaker_and_numbers_by_first_appearance() {
        let mut meeting = Meeting::new("m".into(), "t".into(), 0, "app".into());
        meeting.segments = vec![
            segment(1, Source::App, 0, 4000),
            segment(2, Source::Mic, 4000, 6000),
            segment(3, Source::App, 6000, 9000),
            segment(4, Source::App, 20_000, 21_000),
        ];
        // Model ids are arbitrary: 3 speaks first, then 1 (with a little bleed from 3).
        let turns = [turn(3, 0, 4000), turn(3, 6000, 6500), turn(1, 6400, 9000)];
        assign(&mut meeting, &turns);
        let speakers: Vec<&str> = meeting.segments.iter().map(|s| s.speaker.as_str()).collect();
        assert_eq!(speakers, ["s1", "others", "s2", "others"]);
        assert_eq!(meeting.speakers["s2"], "Speaker 2");
        assert!(meeting.diarized);
    }
}
