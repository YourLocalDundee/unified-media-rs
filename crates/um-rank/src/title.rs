//! Does a release name the title that was asked for?
//!
//! The scope filter checks the year and the season or episode, and until 2026-11-28 nothing
//! checked the name. Indexers do not promise that what they return matches the query: a search
//! for `Shameless S01E01` came back from one of them with `VisionQuest S01E01 1080p WEB
//! H264-CAKES`, a new and well-seeded release with the right episode number, and it was grabbed
//! and imported as Shameless. A wrong answer also counted as an answer, so the item's alternative
//! titles were never tried.
//!
//! [`names_title`] is the missing check, and every automatic search drops the results that fail it
//! before anything is ranked. It is deliberately forgiving, because refusing the right release is
//! a failure too: punctuation, case, accents, `&`/`and`, apostrophes, filler words and a
//! trailing `(year)` do not count; a longer title needs most of its words, not all of them; and a
//! release that runs the words together (`SpiderMan`) still matches. A title that leaves no words
//! to look for matches everything, which is the old behaviour rather than a guess.

/// Words that carry no identity.
const FILLER: [&str; 6] = ["the", "a", "an", "and", "of", "in"];

/// Lowercase, accents folded, `&` as `and`, apostrophes removed, everything that is not a
/// letter or digit a space.
pub(crate) fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.to_lowercase().chars() {
        match c {
            '&' => out.push_str(" and "),
            // "Marvel's" is "marvels" and "Don't" is "dont", which is how release names write them.
            '\'' | '’' | '`' => {}
            // A combining accent typed after its letter ("e" + U+0301) leaves the letter.
            '\u{300}'..='\u{36f}' => {}
            _ => match fold(c) {
                Some(folded) => out.push_str(folded),
                None if c.is_alphanumeric() => out.push(c),
                None => out.push(' '),
            },
        }
    }
    out
}

/// What a title is ordered by: lowercase with accents folded, so "Édith" sits with the Es and not
/// after Z, where the bare character codes would put it.
pub fn sort_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.to_lowercase().chars() {
        match c {
            '\u{300}'..='\u{36f}' => {}
            _ => match fold(c) {
                Some(folded) => out.push_str(folded),
                None => out.push(c),
            },
        }
    }
    out
}

/// The plain letter for every accented Latin letter that Unicode splits into a letter and marks,
/// and for the ligatures and `ø` the reference spells out.
fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǟ' | 'ǡ' | 'ǻ' | 'ȁ' | 'ȃ'
        | 'ȧ' | 'ḁ' | 'ạ' | 'ả' | 'ấ' | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => {
            "a"
        }
        'ḃ' | 'ḅ' | 'ḇ' => "b",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' | 'ḉ' => "c",
        'ď' | 'ḋ' | 'ḍ' | 'ḏ' | 'ḑ' | 'ḓ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ȩ' | 'ḕ' | 'ḗ' | 'ḙ'
        | 'ḛ' | 'ḝ' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế' | 'ề' | 'ể' | 'ễ' | 'ệ' => "e",
        'ḟ' => "f",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' | 'ǧ' | 'ǵ' | 'ḡ' => "g",
        'ĥ' | 'ȟ' | 'ḣ' | 'ḥ' | 'ḧ' | 'ḩ' | 'ḫ' | 'ẖ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ǐ' | 'ȉ' | 'ȋ' | 'ḭ' | 'ḯ' | 'ỉ' | 'ị' => {
            "i"
        }
        'ĵ' | 'ǰ' => "j",
        'ķ' | 'ǩ' | 'ḱ' | 'ḳ' | 'ḵ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ḷ' | 'ḹ' | 'ḻ' | 'ḽ' => "l",
        'ḿ' | 'ṁ' | 'ṃ' => "m",
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ǹ' | 'ṅ' | 'ṇ' | 'ṉ' | 'ṋ' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ǒ' | 'ǫ' | 'ǭ' | 'ȍ' | 'ȏ'
        | 'ȫ' | 'ȭ' | 'ȯ' | 'ȱ' | 'ṍ' | 'ṏ' | 'ṑ' | 'ṓ' | 'ọ' | 'ỏ' | 'ố' | 'ồ' | 'ổ' | 'ỗ'
        | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => "o",
        'ṕ' | 'ṗ' => "p",
        'ŕ' | 'ŗ' | 'ř' | 'ȑ' | 'ȓ' | 'ṙ' | 'ṛ' | 'ṝ' | 'ṟ' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' | 'ṡ' | 'ṣ' | 'ṥ' | 'ṧ' | 'ṩ' => "s",
        'ţ' | 'ť' | 'ț' | 'ṫ' | 'ṭ' | 'ṯ' | 'ṱ' | 'ẗ' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ǔ' | 'ǖ' | 'ǘ' | 'ǚ'
        | 'ǜ' | 'ȕ' | 'ȗ' | 'ṳ' | 'ṵ' | 'ṷ' | 'ṹ' | 'ṻ' | 'ụ' | 'ủ' | 'ứ' | 'ừ' | 'ử' | 'ữ'
        | 'ự' => "u",
        'ṽ' | 'ṿ' => "v",
        'ŵ' | 'ẁ' | 'ẃ' | 'ẅ' | 'ẇ' | 'ẉ' | 'ẘ' => "w",
        'ẋ' | 'ẍ' => "x",
        'ý' | 'ÿ' | 'ŷ' | 'ȳ' | 'ẏ' | 'ẙ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => "y",
        'ź' | 'ż' | 'ž' | 'ẑ' | 'ẓ' | 'ẕ' => "z",
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        _ => return None,
    })
}

fn is_year(word: &str) -> bool {
    word.len() == 4
        && word
            .parse::<u32>()
            .is_ok_and(|y| (1900..=2100).contains(&y))
}

/// The words of a title that a release has to carry: no filler, no one-letter fragments, and no
/// year (the scope filter's year pin owns that).
fn wanted_words(title: &str) -> Vec<String> {
    normalise(title)
        .split_whitespace()
        .filter(|w| w.chars().count() >= 2 && !FILLER.contains(w) && !is_year(w))
        .map(str::to_owned)
        .collect()
}

fn names_one(release_words: &[&str], release_squashed: &str, title: &str) -> Option<bool> {
    let wanted = wanted_words(title);
    if wanted.is_empty() {
        return None;
    }
    let hits = wanted
        .iter()
        .filter(|w| release_words.contains(&w.as_str()))
        .count();
    // Up to three words: all of them, since the last word is often the only difference ("Dragon
    // Ball Kai", "Dragon Ball Super"). Longer titles may lose one word in four.
    let needed = if wanted.len() <= 3 {
        wanted.len()
    } else {
        wanted.len() - wanted.len() / 4
    };
    if hits >= needed {
        return Some(true);
    }
    // `SpiderMan` for "Spider-Man". Only for a title long enough that this is not an accident.
    let squashed: String = wanted.concat();
    Some(squashed.chars().count() >= 6 && release_squashed.contains(&squashed))
}

/// Whether `release` names any of `titles` (the item's title and its alternatives).
///
/// True when no title leaves anything to look for.
pub fn names_title<S: AsRef<str>>(release: &str, titles: &[S]) -> bool {
    let normalised = normalise(release);
    let words: Vec<&str> = normalised.split_whitespace().collect();
    let squashed: String = words.concat();
    let mut judged = false;
    for title in titles {
        match names_one(&words, &squashed, title.as_ref()) {
            Some(true) => return true,
            Some(false) => judged = true,
            None => {}
        }
    }
    !judged
}

/// An item's title followed by its stored alternatives (`monitored_items.alternative_titles`, a
/// JSON list). A malformed column is no alternatives.
pub fn item_titles(title: &str, alternative_titles: Option<&str>) -> Vec<String> {
    let mut titles = vec![title.to_owned()];
    if let Some(alternatives) =
        alternative_titles.and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
    {
        titles.extend(alternatives);
    }
    titles
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(release: &str, title: &str) -> bool {
        names_title(release, &[title])
    }

    #[test]
    fn the_release_that_was_grabbed_as_shameless_is_refused() {
        let titles = item_titles(
            "Shameless",
            Some(r#"["Shameless (US)","Shameless US","Бесстыдники"]"#),
        );
        assert!(!names_title(
            "VisionQuest S01E01 1080p WEB H264-CAKES",
            &titles
        ));
        assert!(names_title(
            "Shameless.US.S01E01.1080p.BluRay.x265-RARBG",
            &titles
        ));
        assert!(names_title("shameless.s01e01.720p.hdtv.x264", &titles));
        assert!(names_title("Бесстыдники S01E01 WEB-DL 1080p", &titles));
    }

    #[test]
    fn every_accented_latin_letter_folds() {
        assert!(names("Mukemmel.Gun.2024.1080p", "Mükemmel Gün"));
        assert!(names("Dag.2012.1080p", "Dağ"));
        assert!(names("Miliard.szczescia.2011.720p", "Miliard szczęścia"));
        assert!(names("Tara.2024.720p", "Țara"));
        assert!(names("Lorinc.2020.1080p", "Lőrinc"));
        // An accent stored as its own character after the letter.
        assert!(names("Leon.1994.1080p", "Le\u{301}on"));
    }

    #[test]
    fn spelling_differences_do_not_count() {
        assert!(names("Pokemon.S01E01.1080p", "Pokémon"));
        assert!(names("Naruto Shippuden - 178 [1080p]", "Naruto Shippūden"));
        assert!(names(
            "Hunter.x.Hunter.2011.S01E08.1080p.WEB-DL",
            "Hunter x Hunter (2011)"
        ));
        assert!(names(
            "Avatar.The.Last.Airbender.S01E01",
            "Avatar: The Last Airbender"
        ));
        assert!(names("Law.and.Order.S01E01", "Law & Order"));
        assert!(names(
            "Marvels.Agents.of.S.H.I.E.L.D.S01E01",
            "Marvel's Agents of S.H.I.E.L.D."
        ));
        // A release that drops a word of a two-word title is found through an alternative title.
        assert!(names_title(
            "Agents.of.SHIELD.S01E01",
            &["Marvel's Agents of S.H.I.E.L.D.", "Agents of SHIELD"]
        ));
        assert!(names("SpiderMan.2002.1080p.BluRay", "Spider-Man"));
        assert!(names(
            "[Group] Dragon Ball Kai - 066 [BD 1080p]",
            "Dragon Ball Kai"
        ));
    }

    #[test]
    fn a_different_show_with_the_same_episode_is_refused() {
        assert!(!names("The.Office.S01E01.1080p", "The Wire"));
        assert!(!names("Dragon.Ball.Super.S01E01", "Dragon Ball Kai"));
        assert!(!names("Breaking.News.S01E01", "Breaking Bad"));
        assert!(!names("House.S01E01.1080p", "The Mouse"));
    }

    #[test]
    fn a_long_title_needs_most_of_its_words() {
        let title = "The Lord of the Rings: The Fellowship of the Ring";
        assert!(names(
            "The.Lord.of.the.Rings.Fellowship.of.the.Ring.2001.EXTENDED.2160p",
            title
        ));
        assert!(names("LOTR.Fellowship.Ring.Lord.2001", title));
        assert!(!names("The.Lord.of.War.2005.1080p", title));
    }

    #[test]
    fn a_title_with_nothing_to_look_for_matches_everything() {
        assert!(names("Anything.S01E01", ""));
        assert!(names("Anything.S01E01", "A"));
        assert!(names("Anything.2010.1080p", "(2010)"));
        // …but one usable alternative is enough to judge by.
        assert!(!names_title("Anything.S01E01", &["A", "Shameless"]));
    }

    #[test]
    fn alternatives_parse_or_are_ignored() {
        assert_eq!(item_titles("X", Some(r#"["Y","Z"]"#)), ["X", "Y", "Z"]);
        assert_eq!(item_titles("X", Some("not json")), ["X"]);
        assert_eq!(item_titles("X", None), ["X"]);
    }

    #[test]
    fn accented_titles_sort_with_their_plain_letters() {
        let mut titles = [
            "Zulu",
            "Élite",
            "elf",
            "Ōkami",
            "E\u{301}dith",
            "Oslo",
            "Amélie",
        ];
        titles.sort_by_key(|t| sort_key(t));
        assert_eq!(
            titles,
            [
                "Amélie",
                "E\u{301}dith",
                "elf",
                "Élite",
                "Ōkami",
                "Oslo",
                "Zulu"
            ]
        );
    }
}
