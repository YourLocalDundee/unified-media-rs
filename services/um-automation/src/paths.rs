//! The library tree, and the one contract every path in this service has to keep.
//!
//! **Every container mounts the library at the same path, and `MEDIA_ROOTS` names the directories
//! inside it that the scanner indexes.** Neither half can be relaxed. The download client resolves
//! the paths it is given, this service resolves its own, and the scanner only ever looks inside
//! `MEDIA_ROOTS` — so a path spelled differently in any one of the three produces a silent failure
//! rather than an error. Files land somewhere real but unwatched (or in a container's writable
//! layer, where they vanish on recreate), and the item never leaves `grabbed`.
//!
//! That is why a target directory is derived from the configured roots rather than written out as
//! a literal, and why a missing root is [`None`] instead of a default: guessing past a
//! misconfiguration is exactly the failure this shape exists to prevent.

use std::path::{Path, PathBuf};

/// Characters that are not safe in a path segment on the filesystems this runs on.
const UNSAFE_IN_SEGMENT: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Make a title safe to use as a directory name, the way the TS `sanitizePath` does.
pub fn sanitize_segment(segment: &str) -> String {
    segment
        .chars()
        .map(|c| {
            if UNSAFE_IN_SEGMENT.contains(&c) {
                '-'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Which half of the library something belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Movie,
    Tv,
}

impl MediaKind {
    /// The `monitored_items.type` values, where anything that is not a movie is a show.
    pub fn of(monitored_type: &str) -> Self {
        if monitored_type == "movie" {
            MediaKind::Movie
        } else {
            MediaKind::Tv
        }
    }

    /// The directory name a root must end in to serve this kind.
    pub fn directory(self) -> &'static str {
        match self {
            MediaKind::Movie => "movies",
            MediaKind::Tv => "tv",
        }
    }
}

/// The configured library roots, and the boundary the directory sweep may not cross.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaRoots(Vec<PathBuf>);

impl MediaRoots {
    /// Parse the colon-separated form the container is configured with, e.g.
    /// `/media/movies:/media/tv`. Blank entries are dropped rather than becoming a root of `""`,
    /// which would make every path look prunable.
    pub fn parse(raw: &str) -> Self {
        MediaRoots(
            raw.split(':')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(PathBuf::from)
                .collect(),
        )
    }

    /// From `MEDIA_ROOTS`, as the TS side reads it. Unset means no roots, which means the directory
    /// sweep does nothing — the safe direction to fail in.
    pub fn from_env() -> Self {
        Self::parse(&std::env::var("MEDIA_ROOTS").unwrap_or_default())
    }

    /// Whether a directory may be removed when it is empty.
    ///
    /// True only *strictly* inside a root: a root itself is never removed, and neither is anything
    /// outside one. The comparison is on whole path components, so `/media/movies-old` is not
    /// inside `/media/movies` on a string prefix.
    pub fn is_prunable(&self, dir: &Path) -> bool {
        self.0
            .iter()
            .any(|root| dir != root.as_path() && dir.starts_with(root))
    }

    /// Whether a path is inside a configured root, or is one.
    ///
    /// Unlike [`Self::is_prunable`] this counts the root itself: a torrent saving straight into a
    /// media root has its data in the library just as much as one in a subdirectory of it.
    pub fn contains(&self, path: &Path) -> bool {
        self.0.iter().any(|root| path.starts_with(root))
    }

    /// Whether anything is configured at all.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The configured root the scanner indexes for this kind of media: the one whose last segment
    /// is `movies` or `tv`.
    ///
    /// `None` when no configured root matches. The caller must refuse to place anything rather
    /// than inventing a path — see the contract at the top of this module.
    pub fn for_kind(&self, kind: MediaKind) -> Option<&Path> {
        self.0.iter().map(PathBuf::as_path).find(|root| {
            root.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(kind.directory()))
        })
    }

    /// The directory a title's files belong in, or `None` when there is no root for its kind.
    ///
    /// A movie gets `Title (Year)` — the shape the scanner and every other tool expect — and a
    /// show gets its title alone, with seasons below it.
    pub fn target_dir(&self, kind: MediaKind, title: &str, year: Option<i64>) -> Option<PathBuf> {
        let root = self.for_kind(kind)?;
        let title = sanitize_segment(title);
        Some(match (kind, year) {
            (MediaKind::Movie, Some(year)) => root.join(format!("{title} ({year})")),
            _ => root.join(title),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_parse_from_the_colon_separated_form() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert!(roots.is_prunable(Path::new("/media/movies/Arrival (2016)")));
        assert!(roots.is_prunable(Path::new("/media/tv/Show/Season 1")));
    }

    #[test]
    fn a_root_itself_is_never_prunable() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert!(!roots.is_prunable(Path::new("/media/movies")));
        assert!(!roots.is_prunable(Path::new("/media/tv")));
    }

    #[test]
    fn nothing_outside_a_root_is_prunable() {
        let roots = MediaRoots::parse("/media/movies");
        assert!(!roots.is_prunable(Path::new("/media")));
        assert!(!roots.is_prunable(Path::new("/")));
        assert!(!roots.is_prunable(Path::new("/srv/other")));
        // Not a string prefix match: this is a different directory that happens to share letters.
        assert!(!roots.is_prunable(Path::new("/media/movies-archive")));
    }

    #[test]
    fn no_roots_configured_means_nothing_is_prunable() {
        // The safe direction to fail in: an unset MEDIA_ROOTS sweeps no directories at all.
        let roots = MediaRoots::parse("");
        assert!(!roots.is_prunable(Path::new("/media/movies/Arrival (2016)")));
        assert_eq!(roots, MediaRoots::default());
    }

    #[test]
    fn blank_entries_do_not_become_a_root_that_matches_everything() {
        let roots = MediaRoots::parse("/media/movies::  :");
        assert!(!roots.is_prunable(Path::new("/etc")));
        assert!(roots.is_prunable(Path::new("/media/movies/Arrival (2016)")));
    }

    #[test]
    fn a_movie_lands_in_a_titled_directory_under_the_movies_root() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert_eq!(
            roots.target_dir(MediaKind::Movie, "Arrival", Some(2016)),
            Some(PathBuf::from("/media/movies/Arrival (2016)"))
        );
        // No year known: the title alone, rather than an empty pair of brackets.
        assert_eq!(
            roots.target_dir(MediaKind::Movie, "Arrival", None),
            Some(PathBuf::from("/media/movies/Arrival"))
        );
    }

    #[test]
    fn a_show_lands_under_the_tv_root_with_no_year() {
        let roots = MediaRoots::parse("/media/movies:/media/tv");
        assert_eq!(
            roots.target_dir(MediaKind::Tv, "Game of Thrones", Some(2011)),
            Some(PathBuf::from("/media/tv/Game of Thrones")),
        );
    }

    #[test]
    fn a_missing_root_is_none_rather_than_a_guessed_path() {
        // Only a movies root configured. Placing a show anywhere would put it outside what the
        // scanner indexes, which fails silently — so nothing is placed at all.
        let roots = MediaRoots::parse("/media/movies");
        assert_eq!(
            roots.target_dir(MediaKind::Tv, "Game of Thrones", None),
            None
        );
        assert_eq!(roots.for_kind(MediaKind::Tv), None);
    }

    #[test]
    fn a_root_is_matched_on_its_last_segment_whatever_its_case() {
        let roots = MediaRoots::parse("/srv/library/Movies:/srv/library/TV");
        assert_eq!(
            roots.for_kind(MediaKind::Movie),
            Some(Path::new("/srv/library/Movies"))
        );
        assert_eq!(
            roots.for_kind(MediaKind::Tv),
            Some(Path::new("/srv/library/TV"))
        );
    }

    #[test]
    fn a_title_with_path_characters_in_it_cannot_escape_its_directory() {
        assert_eq!(sanitize_segment("Face/Off"), "Face-Off");
        assert_eq!(sanitize_segment("../../etc"), "..-..-etc");
        assert_eq!(sanitize_segment("  Arrival  "), "Arrival");
        assert_eq!(
            MediaRoots::parse("/media/movies").target_dir(MediaKind::Movie, "Face/Off", Some(1997)),
            Some(PathBuf::from("/media/movies/Face-Off (1997)"))
        );
    }
}
