use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};
use std::{error::Error, fs::File, path::Path, time::Duration};

pub struct Track {
    pub player: Player,
    pub duration: Option<Duration>,
    end_reported: bool,
}

#[derive(Default)]
pub struct Playback {
    pub track: Option<Track>,
    output: Option<MixerDeviceSink>,
}

impl Playback {
    pub fn needs_update(&self) -> bool {
        self.track
            .as_ref()
            .is_some_and(|track| !track.end_reported && !track.player.is_paused())
    }

    pub fn play(&mut self, path: &Path, volume: f32) -> Result<(), Box<dyn Error>> {
        let source = Decoder::try_from(File::open(path)?)?;
        let output = match &mut self.output {
            Some(output) => output,
            empty => empty.insert(DeviceSinkBuilder::open_default_sink()?),
        };
        let duration = source.total_duration();
        let player = Player::connect_new(output.mixer());
        player.set_volume(volume);
        if let Some(track) = &self.track {
            track.player.stop();
        }
        player.append(source);
        self.track = Some(Track {
            player,
            duration,
            end_reported: false,
        });
        Ok(())
    }

    pub fn take_finished(&mut self) -> bool {
        let Some(track) = &mut self.track else {
            return false;
        };
        track.player.empty() && !std::mem::replace(&mut track.end_reported, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finish_is_reported_once_per_track() {
        let (player, _) = Player::new();
        let mut playback = Playback::default();
        assert!(!playback.take_finished());
        playback.track = Some(Track {
            player,
            duration: None,
            end_reported: false,
        });
        assert!(playback.needs_update());
        assert!(playback.take_finished());
        assert!(!playback.take_finished());
        assert!(!playback.needs_update());
    }
}
