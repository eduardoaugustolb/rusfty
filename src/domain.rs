use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UriKind {
    Track,
    Album,
    Artist,
    Playlist,
    Episode,
    Show,
    Local,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Uri(pub String);

impl Uri {
    pub fn parse(value: &str) -> Option<Self> {
        let rest = value.strip_prefix("spotify:")?;
        let (kind, id) = rest.split_once(':')?;
        if id.is_empty() {
            return None;
        }
        match kind {
            "track" | "album" | "artist" | "playlist" | "episode" | "show" | "local" => {
                Some(Self(value.to_owned()))
            }
            _ => None,
        }
    }

    pub fn kind(&self) -> UriKind {
        match self.0.split(':').nth(1) {
            Some("track") => UriKind::Track,
            Some("album") => UriKind::Album,
            Some("artist") => UriKind::Artist,
            Some("playlist") => UriKind::Playlist,
            Some("episode") => UriKind::Episode,
            Some("show") => UriKind::Show,
            Some("local") => UriKind::Local,
            _ => UriKind::Unknown,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub uri: Option<Uri>,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub local_path: Option<PathBuf>,
}

impl Track {
    pub fn local(path: PathBuf) -> Self {
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self {
            uri: None,
            title,
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            local_path: Some(path),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    pub current: Option<Uri>,
    pub position_ms: u64,
    pub paused: bool,
    pub shuffle: bool,
    pub repeat: RepeatMode,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            current: None,
            position_ms: 0,
            paused: true,
            shuffle: false,
            repeat: RepeatMode::Off,
        }
    }
}

#[derive(Debug, Default)]
pub struct Queue {
    pub items: Vec<Track>,
    pub current: Option<usize>,
}

impl Queue {
    pub fn next_index(&self) -> Option<usize> {
        self.current
            .map(|i| i + 1)
            .filter(|&i| i < self.items.len())
    }

    pub fn previous_index(&self) -> Option<usize> {
        self.current.filter(|&i| i > 0).map(|i| i - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_parses_known_kinds_and_rejects_empty_id() {
        assert_eq!(
            Uri::parse("spotify:track:abc").unwrap().kind(),
            UriKind::Track
        );
        assert_eq!(
            Uri::parse("spotify:playlist:xyz").unwrap().kind(),
            UriKind::Playlist
        );
        assert!(Uri::parse("spotify:track:").is_none());
        assert!(Uri::parse("https://open.spotify.com/track/abc").is_none());
        assert!(Uri::parse("spotify:unknown:abc").is_none());
    }

    #[test]
    fn queue_moves_within_bounds() {
        let mut queue = Queue {
            items: vec![
                Track::local(PathBuf::from("a.mp3")),
                Track::local(PathBuf::from("b.mp3")),
            ],
            current: Some(0),
        };
        assert_eq!(queue.next_index(), Some(1));
        assert_eq!(queue.previous_index(), None);
        queue.current = Some(1);
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), Some(0));
    }
}
