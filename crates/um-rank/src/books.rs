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

/// Words before "by" that make it a reader's credit, not a writer's.
const NARRATOR_WORDS: [&str; 4] = ["narrated", "narrator", "read", "reader"];

fn has_any(words: &[&str], wanted: &[&str]) -> bool {
    words.iter().any(|word| wanted.contains(word))
}

/// Whether the name credits a writer: "by" followed by a name, not after a narrator word and not
/// "by a …" ("written by a high-stakes trader" is a subtitle, not a byline).
fn by_someone(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(at, word)| {
        *word == "by"
            && words
                .get(at + 1)
                .is_some_and(|next| !NOISE_WORDS.contains(next))
            && !(at > 0 && NARRATOR_WORDS.contains(&words[at - 1]))
    })
}

/// A release's words that can tell books apart: no bracketed site tags ("[FreeCourseWeb com]"),
/// HTML entities decoded, no noise words, no single letters.
fn telling_words(text: &str) -> Vec<String> {
    let mut untagged = String::with_capacity(text.len());
    let mut depth = 0u32;
    for c in text.replace("&amp;", "&").chars() {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => untagged.push(c),
            _ => {}
        }
    }
    normalise(&untagged)
        .split_whitespace()
        .filter(|word| word.chars().count() >= 2 && !NOISE_WORDS.contains(word))
        .map(str::to_owned)
        .collect()
}

/// Whether the release names the book's title as one unbroken phrase, with nothing before it but
/// the author's name and format words.
///
/// Every word of the title somewhere in the name is not enough: "Adaptive Mutation-Enhanced
/// Random Forests … Volatile Financial Markets" has both words of "Adaptive Markets", and
/// "Hedge Fund Market Wizards" all of "Market Wizards". Names may lead with the authors, including
/// co-authors ("Gamma Helm Johnson Vlissides - Design Patterns"), but only when the author's
/// surname is among them; anything else before the title makes it another book.
fn title_leads(book: &WantedBook<'_>, release: &str, surname: Option<&str>) -> bool {
    let title = telling_words(book.title);
    let words = telling_words(release);
    if title.is_empty() {
        return false;
    }
    let Some(at) = words
        .windows(title.len())
        .position(|window| window == title.as_slice())
    else {
        return false;
    };
    let before = &words[..at];
    if surname.is_some_and(|surname| before.iter().any(|word| word == surname)) {
        return true;
    }
    let author: Vec<String> = book.author.map(telling_words).unwrap_or_default();
    before.iter().all(|word| {
        author.contains(word)
            || EBOOK_WORDS.contains(&word.as_str())
            || word.chars().all(|c| c.is_ascii_digit())
    })
}

/// "2nd", "3rd", "10th": an edition, not another book.
fn is_ordinal(word: &str) -> bool {
    let digits = word.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && matches!(&word[digits..], "st" | "nd" | "rd" | "th")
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
            // Any audio word: an audiobook or an album. "CBR" is a comic-book file and also a
            // constant-bit-rate MP3, so the ebook words cannot outvote it.
            if audio_named {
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
    let surname = book
        .author
        .map(normalise)
        .and_then(|author| author.split_whitespace().last().map(str::to_owned))
        .filter(|surname| surname.chars().count() >= 2);
    let names_author = surname
        .as_deref()
        .is_some_and(|surname| words.contains(&surname));
    if names_author {
        score += 100;
    }
    if !title_leads(book, release.title, surname.as_deref()) {
        return None;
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
                && !is_ordinal(word)
        })
        .count() as i64;
    // "by" someone, and not this author: another writer's book of the same name ("Enough by
    // Cassidy Hutchinson" for Bogle's "Enough"). "Narrated by" names a reader, not a writer.
    if surname.is_some() && !names_author && by_someone(&words) {
        return None;
    }
    // A title of one or two words is a phrase many books start with ("Quantitative Trading
    // Strategies Using Python" for Chan's "Quantitative Trading"). Without the author's name the
    // release has to be the title alone, give or take the format and edition.
    // A narrator's name ("narrated by Andy Serkis") is not part of the title.
    let before_narrator: Vec<&str> = words
        .iter()
        .take_while(|word| !NARRATOR_WORDS.contains(*word))
        .copied()
        .collect();
    let extra_before_narrator = before_narrator
        .iter()
        .filter(|word| {
            word.chars().count() >= 2
                && !word.chars().all(|c| c.is_ascii_digit())
                && !known.iter().any(|k| k == *word)
                && !EBOOK_WORDS.contains(word)
                && !AUDIOBOOK_WORDS.contains(word)
                && !NOISE_WORDS.contains(word)
                && !is_ordinal(word)
        })
        .count();
    if surname.is_some()
        && !names_author
        && extra_before_narrator > 0
        && telling_words(book.title).len() <= 2
    {
        return None;
    }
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
    fn the_research_list_grabs_are_told_apart() {
        // Real releases from the first run over the research reading list (Nov 30, 2026): what the
        // old rule grabbed, and whether it was the book.
        const CASES: &[(&str, &str, &str, bool)] = &[
            // The wrong book.
            ("Enough", "John C. Bogle", "Enough by Cassidy Hutchinson EPUB", false),
            ("Investment Valuation", "Aswath Damodaran", "Equity Valuation   Models from Leading Investment Banks.pdf", false),
            ("Investment Valuation", "Aswath Damodaran", "The investment banker's valuation of a bond issue [PDF]", false),
            ("Adaptive markets", "Andrew W. Lo", "Adaptive Mutation-Enhanced Random Forests for Predictive Modeling in Volatile Financial Markets", false),
            ("Trading Volatility", "Colin Bennett", "Volatility Trading 2e   Euan Sinclair pdf", false),
            ("Trading Psychology 2. 0", "Brett N. Steenbarger", "Andrew-Aziz-Mike-Baehr--Mastering-Trading-Psychology-Improve-Your-Trading-with-F..", false),
            ("Trading Price Action Trends", "Al Brooks", "Follow Price Action Trends   Forex Trading System   Laurentiu Damir pdf", false),
            ("Markets in profile", "James F. Dalton", "Joint Shaping and Altering the Demand Profile by Residential Plug-in Electric Vehicles for Forward and Spot Markets in Smart Grids", false),
            ("The volatility smile", "Emanuel Derman", "Arbitrage-free prediction of the implied volatility smile", false),
            ("Quantitative Value", "Wesley R. Gray", "DTIC ADA047087: The Qualitative and Quantitative Value of Tactical Mobility.", false),
            ("Beat the Market", "Edward O. Thorp", "Beat the Odds. Career Buoyancy Tactics for Today's Turbulent Job Market.", false),
            ("Structured design", "Edward Yourdon", "GE--Structured Analysis and Design Training.", false),
            ("Machine Trading", "Ernest P. Chan", "Machine Learning for Algorithmic Trading by Stefan Jansen EPUB", false),
            ("Forecasting", "Spyros G. Makridakis", "Mohanty-S-Artificial-Intelligence-in-Forecasting-Tools-and-Techniques-2024-[andr..", false),
            ("Analysis of financial time series", "Ruey S. Tsay", "Topological Data Analysis of Financial Time Series: Landscapes of Crashes", false),
            ("How Markets Really Work", "Larry Connors", "Life in the Financial Markets: How They Really Work And Why They Matter To You b..", false),
            ("More Than You Know", "Michael J. Mauboussin", "Did You Know Science Amazing Answers To More Than 200 Awesome Qu", false),
            ("Quantitative momentum", "Wesley R. Gray", "Quantitative measurement of orbital angular momentum in electron microscopy", false),
            ("Efficiently inefficient", "Lasse Heje Pedersen", "NASA Technical Reports Server (NTRS) 20120009251: An Inefficient Fin Non-Dimensional Parameter to Measure Gas Temperatures Efficiently", false),
            ("Economic Forecasting", "Graham Elliott", "Analytical forecasting of aggregate economic activity", false),
            ("Empirical Market Microstructure", "Joel Hasbrouck", "Takeover annoucements, information asymmetry, and market microstructure : an empirical study", false),
            ("Dynamic hedging", "Nassim Nicholas Taleb", "Preliminary remarks on option pricing and dynamic hedging", false),
            ("The Signal and the Noise", "Nate Silver", "Asian Dub Foundation - The Signal And The Noise 2013 Electronic 320kbps CBR MP3 ..", false),
            ("Systematic Trading", "Robert Carver", "Systematic Options Trading 2011 epub", false),
            ("Stochastic volatility modeling", "Lorenzo Bergomi", "Reduced Order Modeling for Heston Stochastic Volatility Model", false),
            ("Street smarts", "Laurence A. Connors", "Project Manager Street Smarts PDF", false),
            ("Expected Returns", "Antti Ilmanen", "Investing Amid Low Expected Returns Antti Ilmanen", false),
            ("Asset Management", "Andrew Ang", "Digital Asset Management [PDF]", false),
            ("Market wizards", "Jack D. Schwager", "Hedge Fund Market Wizards by Jack D. Schwager (SaMeep104).pdf", false),
            // The right book, with and without the author in the name.
            ("Hedge fund market wizards", "Jack D. Schwager", "Hedge Fund Market Wizards by Jack D. Schwager (SaMeep104).pdf", true),
            ("The Snowball", "Alice Schroeder", "The Snowball_ Warren Buffett and the by Alice Schroeder EPUB", true),
            ("Why Stock Markets Crash", "Didier Sornette", "Didier Sornette Why Stock Markets Crash Critical Events In Complex Financial Systems Princeton University Press ( 2017) ( 1) pdf", true),
            ("Think & Trade Like a Champion", "Mark Minervini", "Think &amp; Trade Like a Champion pdf", true),
            ("Japanese candlestick charting techniques", "Steve Nison", "Nison, Steve   Japanese Candlestick Charting Techniques.pdf", true),
            ("The Psychology of Trading", "Brett N. Steenbarger", "[-FreeCourseWeb-com-]-The-Psychology-of-Trading--Tools-and-Techniques-for-Mindin.. epub", false),
            ("Design Patterns", "Erich Gamma", "Gamma Helm Johnson Vlissides - Design Patterns, [Pdf + CD Html - Eng] [TNTVillag..", true),
            ("Trades, Quotes and Prices", "Jean-Philippe Bouchaud", "[ FreeCourseWeb com ] Trades  Quotes and Prices (EPUB)", true),
            ("Evidence-Based Technical Analysis", "David R Aronson", "Evidence Based Technical Analysis pdf", true),
            // A two-word title running on without the author: possibly this book's subtitle, but
            // as likely another book's title, so refused; the author-named release is taken.
            ("The disciplined trader", "Mark Douglas", "The Disciplined Trader Developing Winning Attitudes epub", false),
            ("The disciplined trader", "Mark Douglas", "The Disciplined Trader by Mark Douglas epub", true),
            ("Quantitative trading", "Ernest P. Chan", "Quantitative-Trading-Strategies-Using-Python--Technical-Analysis-Statistical-T-[.. pdf", false),
            ("Asset Pricing", "John H. Cochrane", "Asset Pricing in an Imperfect World pdf", false),
            ("Clean Architecture", "Robert C. Martin", "The Clean Architecture in PHP (PDF and epub)", false),
            ("Algorithmic Trading", "Ernie Chan", "Algorithmic Trading pdf", true),
            ("Advanced Portfolio Management", "Giuseppe A. Paleologo", "Advanced Portfolio Management A Quant's Guide for Fundamental Investors pdf", true),
            ("Maximum Trading Gains with Anchored VWAP", "Brian Shannon", "[business] Maximum Trading Gains With Anchored VWAP by Brian Shannon PDF", true),
            ("Beat the Dealer", "Edward O. Thorp", "Thorp, Edward O. Beat The Dealer A Winning Strategy For The Game Of Twenty One ( 1966, Random House) pdf", true),
            ("Enough", "John C. Bogle", "John C. Bogle - Enough. (2008) [EPUB]", true),
            ("Best Loser Wins", "Tom Hougaard", "Best-Loser-Wins--Why-Normal-Thinking-Never-Wins-the-Trading-Game--written-by-a-h.. epub", true),
        ];
        let books = ["7000".to_string()];
        let mut wrong = Vec::new();
        for &(title, author, name, is_it) in CASES {
            let wanted = WantedBook {
                title,
                author: Some(author),
                format: BookFormat::Ebook,
            };
            if score(&wanted, &release(name, &books, 9)).is_some() != is_it {
                wrong.push(format!("{title} <- {name}"));
            }
        }
        assert!(wrong.is_empty(), "told apart wrongly: {wrong:#?}");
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
