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
    /// Move the item at `from` to `to`, keeping `current` on the same
    /// item: if the moved item was current, `current` becomes `to`;
    /// if the current item was crossed by the move, it shifts by one.
    ///
    /// Invariant (preserved by every editing method here): `current`
    /// is always `None` or a valid index into `items`. Out-of-bounds
    /// indices return `false` without mutating anything.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from >= self.items.len() || to >= self.items.len() {
            return false;
        }
        if from == to {
            return true;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        if let Some(current) = self.current {
            self.current = Some(if current == from {
                to
            } else if from < to && current > from && current <= to {
                current - 1
            } else if to < from && current >= to && current < from {
                current + 1
            } else {
                current
            });
        }
        true
    }

    /// Remove and return the item at `index`, adjusting `current`:
    /// removing before it shifts it down by one; removing it makes
    /// `current` point at the item that took its place (or the new
    /// last item, when the removed one was last); an empty queue or
    /// an out-of-bounds index yields `None` current / no removal.
    ///
    /// The caller decides what the new `current` means for playback
    /// (e.g. stopping a local pipeline whose track left the queue).
    pub fn remove(&mut self, index: usize) -> Option<Track> {
        if index >= self.items.len() {
            return None;
        }
        let removed = self.items.remove(index);
        if let Some(current) = self.current {
            self.current = if self.items.is_empty() {
                None
            } else if index < current {
                Some(current - 1)
            } else if index == current {
                Some(index.min(self.items.len() - 1))
            } else {
                Some(current)
            };
        }
        Some(removed)
    }

    /// Empty the queue and clear `current`.
    pub fn clear(&mut self) {
        self.items.clear();
        self.current = None;
    }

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

    fn named_queue(labels: &[&str], current: Option<usize>) -> Queue {
        Queue {
            items: labels
                .iter()
                .map(|label| Track::local(PathBuf::from(format!("{label}.mp3"))))
                .collect(),
            current,
        }
    }

    fn titles(queue: &Queue) -> Vec<&str> {
        queue
            .items
            .iter()
            .map(|track| track.title.trim_end_matches(".mp3"))
            .collect()
    }

    #[test]
    fn move_current_item_follows_it_forward_and_backward() {
        let mut queue = named_queue(&["a", "b", "c", "d"], Some(1));
        assert!(queue.move_item(1, 3));
        assert_eq!(titles(&queue), ["a", "c", "d", "b"]);
        assert_eq!(queue.current, Some(3));
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), Some(2));

        let mut queue = named_queue(&["a", "b", "c", "d"], Some(2));
        assert!(queue.move_item(2, 0));
        assert_eq!(titles(&queue), ["c", "a", "b", "d"]);
        assert_eq!(queue.current, Some(0));
        assert_eq!(queue.next_index(), Some(1));
        assert_eq!(queue.previous_index(), None);
    }

    #[test]
    fn move_across_current_shifts_it_by_one_in_both_directions() {
        // Forward move crossing current: c slips one down.
        let mut queue = named_queue(&["a", "b", "c", "d"], Some(2));
        assert!(queue.move_item(0, 2));
        assert_eq!(titles(&queue), ["b", "c", "a", "d"]);
        assert_eq!(queue.current, Some(1));
        assert_eq!(queue.previous_index(), Some(0));
        assert_eq!(queue.next_index(), Some(2));

        // Backward move crossing current: b slips one up.
        let mut queue = named_queue(&["a", "b", "c", "d"], Some(1));
        assert!(queue.move_item(3, 1));
        assert_eq!(titles(&queue), ["a", "d", "b", "c"]);
        assert_eq!(queue.current, Some(2));
        assert_eq!(queue.previous_index(), Some(1));
        assert_eq!(queue.next_index(), Some(3));
    }

    #[test]
    fn move_not_crossing_current_and_without_current_keeps_current() {
        let mut queue = named_queue(&["a", "b", "c", "d"], Some(3));
        assert!(queue.move_item(0, 1));
        assert_eq!(titles(&queue), ["b", "a", "c", "d"]);
        assert_eq!(queue.current, Some(3));

        let mut queue = named_queue(&["a", "b"], None);
        assert!(queue.move_item(0, 1));
        assert_eq!(titles(&queue), ["b", "a"]);
        assert_eq!(queue.current, None);
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), None);
    }

    #[test]
    fn move_out_of_bounds_or_onto_itself() {
        let mut queue = named_queue(&["a", "b"], Some(0));
        assert!(!queue.move_item(0, 2));
        assert!(!queue.move_item(2, 0));
        assert!(!queue.move_item(5, 9));
        assert_eq!(titles(&queue), ["a", "b"]);
        assert_eq!(queue.current, Some(0));

        assert!(queue.move_item(1, 1));
        assert_eq!(titles(&queue), ["a", "b"]);
        assert_eq!(queue.current, Some(0));

        let mut empty = named_queue(&[], None);
        assert!(!empty.move_item(0, 0));
        assert!(empty.items.is_empty());
        assert_eq!(empty.current, None);
    }

    #[test]
    fn remove_before_and_after_current() {
        let mut queue = named_queue(&["a", "b", "c", "d"], Some(2));
        let removed = queue.remove(0).unwrap();
        assert_eq!(removed.title, "a.mp3");
        assert_eq!(titles(&queue), ["b", "c", "d"]);
        assert_eq!(queue.current, Some(1));

        let mut queue = named_queue(&["a", "b", "c", "d"], Some(0));
        assert_eq!(queue.remove(2).unwrap().title, "c.mp3");
        assert_eq!(titles(&queue), ["a", "b", "d"]);
        assert_eq!(queue.current, Some(0));

        let mut queue = named_queue(&["a", "b", "c"], None);
        assert_eq!(queue.remove(1).unwrap().title, "b.mp3");
        assert_eq!(queue.current, None);
    }

    #[test]
    fn remove_current_points_at_successor_last_or_empty() {
        // Middle: the successor takes the same index.
        let mut queue = named_queue(&["a", "b", "c", "d"], Some(1));
        assert_eq!(queue.remove(1).unwrap().title, "b.mp3");
        assert_eq!(titles(&queue), ["a", "c", "d"]);
        assert_eq!(queue.current, Some(1));
        assert_eq!(queue.items[1].title, "c.mp3");
        assert_eq!(queue.next_index(), Some(2));
        assert_eq!(queue.previous_index(), Some(0));

        // Last: fall back to the new last item.
        let mut queue = named_queue(&["a", "b", "c"], Some(2));
        assert_eq!(queue.remove(2).unwrap().title, "c.mp3");
        assert_eq!(queue.current, Some(1));
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), Some(0));

        // Only item: empty queue, no current.
        let mut queue = named_queue(&["a"], Some(0));
        assert_eq!(queue.remove(0).unwrap().title, "a.mp3");
        assert!(queue.items.is_empty());
        assert_eq!(queue.current, None);
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), None);
    }

    #[test]
    fn remove_out_of_bounds_does_not_mutate() {
        let mut queue = named_queue(&["a", "b"], Some(1));
        assert!(queue.remove(2).is_none());
        assert!(queue.remove(99).is_none());
        assert_eq!(titles(&queue), ["a", "b"]);
        assert_eq!(queue.current, Some(1));

        let mut empty = named_queue(&[], None);
        assert!(empty.remove(0).is_none());
        assert_eq!(empty.current, None);
    }

    #[test]
    fn clear_empties_with_and_without_current() {
        let mut queue = named_queue(&["a", "b"], Some(1));
        queue.clear();
        assert!(queue.items.is_empty());
        assert_eq!(queue.current, None);
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), None);

        let mut queue = named_queue(&["a"], None);
        queue.clear();
        assert!(queue.items.is_empty());
        assert_eq!(queue.current, None);

        let mut empty = named_queue(&[], None);
        empty.clear();
        assert!(empty.items.is_empty());
        assert_eq!(empty.current, None);
    }

    #[test]
    fn next_and_previous_stay_coherent_after_edits() {
        let mut queue = named_queue(&["a", "b", "c", "d"], Some(1));
        // Move current (b) to the end: no next, previous is d.
        assert!(queue.move_item(1, 3));
        assert_eq!(queue.current, Some(3));
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), Some(2));
        // Remove an item before current (a): b shifts down with it.
        assert_eq!(queue.remove(0).unwrap().title, "a.mp3");
        assert_eq!(titles(&queue), ["c", "d", "b"]);
        assert_eq!(queue.current, Some(2));
        assert_eq!(queue.previous_index(), Some(1));
        // Remove current at the end: fall back to d.
        assert_eq!(queue.remove(2).unwrap().title, "b.mp3");
        assert_eq!(queue.current, Some(1));
        assert_eq!(queue.items[1].title, "d.mp3");
        assert_eq!(queue.next_index(), None);
        assert_eq!(queue.previous_index(), Some(0));
        // Move d (current) to the front: previous disappears.
        assert!(queue.move_item(1, 0));
        assert_eq!(titles(&queue), ["d", "c"]);
        assert_eq!(queue.current, Some(0));
        assert_eq!(queue.previous_index(), None);
        assert_eq!(queue.next_index(), Some(1));
    }
}
