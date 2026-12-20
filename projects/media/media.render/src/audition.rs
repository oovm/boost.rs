//! Non-destructive monitoring for every host using the scene mixer.
use media_scene::{Item, Project};
use media_types::Error;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// An empty selection plays the authored mix. Mute wins over solo.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioSelection {
    /// Bypass all console processing, including shared returns.
    pub dry: bool,
    /// Track or group names to isolate.
    pub solo: Vec<String>,
    /// Track or group names to silence.
    pub mute: Vec<String>,
}

/// A distinct source track, including the fallback name of an unlabelled family.
#[derive(Debug, Serialize)]
pub struct MonitorTrack {
    /// Stable track identity.
    pub track: String,
    /// Optional grouping, shared across source families.
    pub group: Option<String>,
    /// Number of placements feeding the track.
    pub placements: usize,
}

#[derive(Default)]
struct Inventory {
    tracks: BTreeMap<String, MonitorTrack>,
    groups: BTreeSet<String>,
    active: BTreeSet<String>,
}

impl Inventory {
    fn include(&mut self, selection: &AudioSelection, track: &Option<String>, group: &Option<String>, family: &str) -> Result<bool, Error> {
        let name = track.as_deref().unwrap_or(family);
        if name.trim().is_empty() || group.as_deref().is_some_and(|g| g.trim().is_empty()) {
            return Err(Error::invalid_input("Empty audio track or group"));
        }
        let meta =
            self.tracks.entry(name.to_owned()).or_insert_with(|| MonitorTrack { track: name.to_owned(), group: group.clone(), placements: 0 });
        if meta.group != *group {
            return Err(Error::invalid_input(format!("Conflicting groups for audio track {name}")));
        }
        meta.placements += 1;
        if let Some(g) = group {
            self.groups.insert(g.clone());
        }
        let matches = |id: &String| id == name || Some(id) == group.as_ref();
        let include = (selection.solo.is_empty() || selection.solo.iter().any(matches)) && !selection.mute.iter().any(matches);
        if include {
            self.active.insert(name.to_owned());
        }
        Ok(include)
    }

    fn check(&self, selection: &AudioSelection) -> Result<(), Error> {
        for group in &self.groups {
            if self.tracks.contains_key(group) {
                return Err(Error::invalid_input(format!("Ambiguous audio track and group: {group}")));
            }
        }
        for name in selection.solo.iter().chain(&selection.mute) {
            if !self.tracks.contains_key(name) && !self.groups.contains(name) {
                return Err(Error::invalid_input(format!("Unknown audio track or group: {name}")));
            }
        }
        Ok(())
    }
}

/// Apply a monitor selection to a private project copy. Validate the original
/// routing first, so muting a key is distinct from misspelling its name.
pub(crate) fn select(project: &mut Project, selection: &AudioSelection) -> Result<Vec<MonitorTrack>, Error> {
    let mut inventory = Inventory::default();
    if let Some(audio) = &mut project.audio {
        macro_rules! optional {
            ($field:ident) => {
                if let Some(source) = &audio.$field {
                    if !inventory.include(selection, &source.track, &source.group, stringify!($field))? {
                        audio.$field = None;
                    }
                }
            };
        }
        macro_rules! filter {
            ($field:ident) => {{
                let sources = std::mem::take(&mut audio.$field);
                for source in sources {
                    if inventory.include(selection, &source.track, &source.group, stringify!($field))? {
                        audio.$field.push(source);
                    }
                }
            }};
        }
        optional!(bgm);
        optional!(narration);
        filter!(sfx);
        filter!(clips);
        filter!(notes);
        filter!(phrases);
        filter!(voice);
        filter!(patterns);
    }
    for scene in &mut project.scenes {
        for node in &mut scene.items {
            if let Item::Video { audio, .. } = &mut node.item {
                if let Some(source) = audio {
                    if !inventory.include(selection, &source.track, &source.group, "video")? {
                        *audio = None;
                        project.audio.get_or_insert_with(Default::default);
                    }
                }
            }
        }
    }
    inventory.check(selection)?;
    if let Some(audio) = &mut project.audio {
        if selection.dry {
            audio.mix = None;
        }
        else if let Some(mix) = &mut audio.mix {
            let mut assigned = BTreeSet::new();
            for strip in &mix.tracks {
                if !inventory.tracks.contains_key(&strip.track) || !assigned.insert(&strip.track) {
                    return Err(Error::invalid_input(format!("Invalid or duplicate mix track: {}", strip.track)));
                }
                if let Some((key, _)) = &strip.duck {
                    if key == &strip.track || !inventory.tracks.contains_key(key) {
                        return Err(Error::invalid_input(format!("Invalid sidechain: {key}")));
                    }
                }
            }
            mix.tracks.retain(|s| inventory.active.contains(&s.track));
            for strip in &mut mix.tracks {
                if strip.duck.as_ref().is_some_and(|(key, _)| !inventory.active.contains(key)) {
                    strip.duck = None;
                }
            }
        }
    }
    Ok(inventory.tracks.into_values().collect())
}

/// Enumerate tracks without loading fonts, decoding media or producing samples.
pub fn monitor_tracks(json: &str) -> Result<Vec<MonitorTrack>, Error> {
    let value = data_text_json::data::parse_data(json).map_err(|e| Error::invalid(format!("project json: {e}")))?;
    let mut project = <Project as data_model::FromData>::from_data(&value).map_err(|e| Error::invalid(format!("project json: {e}")))?;
    select(&mut project, &AudioSelection::default())
}

/// Exact interval and downsampled peak envelope of the published stereo file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioPreview {
    /// Samples per channel.
    pub samples: usize,
    /// WAV sample rate.
    pub sample_rate: u32,
    /// First included project frame.
    pub start_frame: u32,
    /// First excluded project frame.
    pub end_frame: u32,
    /// Maximum absolute stereo sample per equal interval, before playback.
    pub peaks: Vec<f32>,
    /// Offset of the first largest sample, relative to the excerpt.
    pub peak_sample: Option<usize>,
}

impl AudioPreview {
    pub(crate) fn measure(pcm: &[f32], sample_rate: u32, range: crate::FrameRange) -> Self {
        let samples = pcm.len() / 2;
        let bins = samples.min(480);
        let mut peaks = vec![0.0_f32; bins];
        let mut maximum = 0.0;
        let mut peak_sample = None;
        for (i, pair) in pcm.chunks_exact(2).enumerate() {
            let amp = pair[0].abs().max(pair[1].abs());
            let bin = (i as u64 * bins as u64 / samples as u64) as usize;
            peaks[bin] = peaks[bin].max(amp);
            if amp > maximum {
                maximum = amp;
                peak_sample = Some(i);
            }
        }
        Self { samples, sample_rate, start_frame: range.start, end_frame: range.end, peaks, peak_sample }
    }
}
