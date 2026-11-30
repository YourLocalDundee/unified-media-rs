//! Which release is this book, in the format asked for?
//!
//! Book releases have no quality ladder to rank on, so the rules are few: the name has to carry the
//! book's title ([`crate::title::names_title`]); it has to look like the format asked for, by a
//! marker in its name or by the indexer's category; it must not be a video; and among what is left
//! the author's name, then seeders, decide.

use crate::title::{names_title, normalise};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookFormat {
    Ebook,
    Audiobook,
}

impl BookFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ebook" => Some(Self::Ebook),
            "audiobook" => Some(Self::Audiobook),
            _ => None,
        }
    }

    /// The Torznab categories to search: Books, and Audio/Audiobook.
    pub fn categories(self) -> &'static str {
        match self {
            Self::Ebook => "7000",
            Self::Audiobook => "3030,3000",
        }
    }
}

const EBOOK_WORDS: [&str; 13] = [
    "epub", "mobi", "azw3", "azw", "pdf", "ebook", "ebooks", "kindle", "fb2", "djvu", "cbz", "cbr",
    "retail",
];
const AUDIOBOOK_WORDS: [&str; 8] = [
    "audiobook",
    "audiobooks",
    "m4b",
    "mp3",
    "unabridged",
    "narrated",
    "audible",
    "aac",
];
const VIDEO_WORDS: [&str; 12] = [
    "2160p", "1080p", "720p", "480p", "x264", "x265", "h264", "h265", "hevc", "bluray", "webrip",
    "hdtv",
];
const PACK_WORDS: [&str; 8] = [
    "collection",
    "pack",
    "complete",
    "anthology",
    "bundle",
    "series",
    "trilogy",
    "books",
];
/// Words a release name carries that say nothing about which book it is.
const NOISE_WORDS: [&str; 16] = [
    "by", "edition", "ed", "en", "eng", "english", "read", "narrator", "the", "a", "an", "and",
    "of", "in", "flac", "cd",
];
/// Each word in a release name that is not the title, the author, the format or noise suggests a
/// different book (a study of it, a companion to it), and costs this much.
const EXTRA_WORD_PENALTY: i64 = 15;
const EXTRA_WORDS_MAX_PENALTY: i64 = 90;

/// Largest sizes that are still one book rather than a library dump.
const EBOOK_MAX_BYTES: u64 = 500 * 1024 * 1024;
const AUDIOBOOK_MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024;

fn has_any(words: &[&str], wanted: &[&str]) -> bool {
    words.iter().any(|word| wanted.contains(word))
}

/// What the book is, as far as a release name has to match it.
pub struct WantedBook<'a> {
    pub title: &'a str,
    pub author: Option<&'a str>,
    pub format: BookFormat,
}

/// One release as the indexers returned it.
pub struct BookRelease<'a> {
    pub title: &'a str,
    pub categories: &'a [String],
    pub size: u64,
    pub seeders: u32,
}

/// How good a match `release` is for `book`, or `None` when it is not this book in this format.
pub fn score(book: &WantedBook<'_>, release: &BookRelease<'_>) -> Option<i64> {
    if release.seeders == 0 || !names_title(release.title, &[book.title]) {
        return None;
    }
    let normalised = normalise(release.title);
    let words: Vec<&str> = normalised.split_whitespace().collect();
    if has_any(&words, &VIDEO_WORDS) {
        return None;
    }
    let in_category = |prefix: &str| release.categories.iter().any(|c| c.starts_with(prefix));
    let ebook_named = has_any(&words, &EBOOK_WORDS);
    let audio_named = has_any(&words, &AUDIOBOOK_WORDS);

    let (marked, max) = match book.format {
        BookFormat::Ebook => {
            if audio_named && !ebook_named {
                return None;
            }
            (ebook_named || in_category("7"), EBOOK_MAX_BYTES)
        }
        BookFormat::Audiobook => {
            if ebook_named && !audio_named {
                return None;
            }
            (audio_named || in_category("3030"), AUDIOBOOK_MAX_BYTES)
        }
    };
    if !marked || release.size > max {
        return None;
    }

    let mut score = 100;
    // The author's surname, the part every naming style keeps.
    if let Some(surname) = book
        .author
        .map(normalise)
        .and_then(|author| author.split_whitespace().last().map(str::to_owned))
        .filter(|surname| surname.chars().count() >= 2)
    {
        if words.contains(&surname.as_str()) {
            score += 100;
        }
    }
    if has_any(&words, &PACK_WORDS) {
        score -= 150;
    }
    let known: Vec<String> = normalise(book.title)
        .split_whitespace()
        .chain(
            book.author
                .map(normalise)
                .unwrap_or_default()
                .split_whitespace(),
        )
        .map(str::to_owned)
        .collect();
    let extra = words
        .iter()
        .filter(|word| {
            word.chars().count() >= 2
                && !word.chars().all(|c| c.is_ascii_digit())
                && !known.iter().any(|k| k == *word)
                && !EBOOK_WORDS.contains(word)
                && !AUDIOBOOK_WORDS.contains(word)
                && !NOISE_WORDS.contains(word)
        })
        .count() as i64;
    score -= (extra * EXTRA_WORD_PENALTY).min(EXTRA_WORDS_MAX_PENALTY);
    // Seeders break ties between good matches; they never outweigh being the right book.
    Some(score + i64::from(release.seeders.min(50)))
}

/// The index of the best release for `book`, if any is this book in this format.
pub fn pick(book: &WantedBook<'_>, releases: &[BookRelease<'_>]) -> Option<usize> {
    releases
        .iter()
        .enumerate()
        .filter_map(|(index, release)| score(book, release).map(|score| (index, score)))
        .max_by_key(|&(index, score)| (score, std::cmp::Reverse(index)))
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release<'a>(title: &'a str, categories: &'a [String], seeders: u32) -> BookRelease<'a> {
        BookRelease {
            title,
            categories,
            size: 5 * 1024 * 1024,
            seeders,
        }
    }

    const HOBBIT_EBOOK: WantedBook<'static> = WantedBook {
        title: "The Hobbit",
        author: Some("J.R.R. Tolkien"),
        format: BookFormat::Ebook,
    };
    const HOBBIT_AUDIO: WantedBook<'static> = WantedBook {
        title: "The Hobbit",
        author: Some("J.R.R. Tolkien"),
        format: BookFormat::Audiobook,
    };

    #[test]
    fn an_ebook_is_found_by_its_format_or_its_category() {
        let none: [String; 0] = [];
        let books = ["7000".to_string()];
        assert!(score(
            &HOBBIT_EBOOK,
            &release("J.R.R. Tolkien - The Hobbit (1937) [EPUB]", &none, 5)
        )
        .is_some());
        assert!(score(&HOBBIT_EBOOK, &release("The Hobbit - Tolkien", &books, 5)).is_some());
        assert!(
            score(&HOBBIT_EBOOK, &release("The Hobbit - Tolkien", &none, 5)).is_none(),
            "nothing says it is a book"
        );
    }

    #[test]
    fn the_wrong_format_and_films_are_refused() {
        let none: [String; 0] = [];
        let audio_cat = ["3030".to_string()];
        assert!(score(
            &HOBBIT_EBOOK,
            &release("The Hobbit - Tolkien - Unabridged Audiobook M4B", &none, 9)
        )
        .is_none());
        assert!(score(
            &HOBBIT_AUDIO,
            &release("Tolkien - The Hobbit [EPUB]", &none, 9)
        )
        .is_none());
        assert!(score(
            &HOBBIT_AUDIO,
            &release("The Hobbit narrated by Andy Serkis MP3", &none, 9)
        )
        .is_some());
        assert!(score(
            &HOBBIT_AUDIO,
            &release("The Hobbit - Tolkien", &audio_cat, 9)
        )
        .is_some());
        assert!(score(
            &HOBBIT_EBOOK,
            &release("The Hobbit 2012 1080p BluRay x264", &["7000".into()], 50)
        )
        .is_none());
    }

    #[test]
    fn another_book_or_a_dead_release_is_refused() {
        let none: [String; 0] = [];
        assert!(score(
            &HOBBIT_EBOOK,
            &release("Tolkien - The Silmarillion [EPUB]", &none, 30)
        )
        .is_none());
        assert!(score(
            &HOBBIT_EBOOK,
            &release("Tolkien - The Hobbit [EPUB]", &none, 0)
        )
        .is_none());
    }

    #[test]
    fn a_library_dump_is_not_one_book() {
        let none: [String; 0] = [];
        let mut huge = release("Tolkien - The Hobbit and more [EPUB]", &none, 40);
        huge.size = 2 * 1024 * 1024 * 1024;
        assert!(score(&HOBBIT_EBOOK, &huge).is_none());
    }

    #[test]
    fn a_book_about_the_book_loses_to_the_book() {
        let none: [String; 0] = [];
        // Real release names from the indexers, 2026-11-30.
        let releases = [
            release(
                "Exploring J.R.R. Tolkien's The Hobbit by Corey Olsen ePUB eBOOK-",
                &none,
                45,
            ),
            release(
                "An A-Z of JRR Tolkien's The Hobbit by Sarah Oliver EPUB",
                &none,
                40,
            ),
            release(
                "J.R.R. Tolkien   The Hobbit (Middle Earth Universe) (epub)",
                &none,
                6,
            ),
        ];
        assert_eq!(pick(&HOBBIT_EBOOK, &releases), Some(2));

        let releases = [
            release(
                "Unabridged Lord of the Rings Trilogy and The Hobbit Audiobooks -",
                &none,
                50,
            ),
            release("The.Hobbit.J.R.R.Tolkien.Audiobook.MP3-JD07", &none, 4),
        ];
        assert_eq!(pick(&HOBBIT_AUDIO, &releases), Some(1));
    }

    #[test]
    fn the_author_then_seeders_decide() {
        let none: [String; 0] = [];
        let releases = [
            release("The Hobbit [EPUB]", &none, 80),
            release("J.R.R. Tolkien - The Hobbit [EPUB]", &none, 10),
            release(
                "Tolkien Complete Collection - The Hobbit, LOTR [EPUB]",
                &none,
                90,
            ),
        ];
        assert_eq!(pick(&HOBBIT_EBOOK, &releases), Some(1));
        assert_eq!(pick(&HOBBIT_EBOOK, &[]), None);
    }
}
