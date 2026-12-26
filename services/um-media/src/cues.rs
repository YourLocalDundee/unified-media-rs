//! Subtitle events to the few lines a player should show at once.
//!
//! A styled (ASS) track is a drawing, not a transcript: one line is drawn several times over itself
//! for its outline, glow and color sweep, and a sign or a name in the credits is placed on the
//! picture where the original is. WebVTT made of it word for word has neither the layers nor the
//! places, so every copy and every credit lands in one pile at the bottom. In one library an opening
//! song line was drawn 47 times.
//!
//! So: the same words at the same time are one cue; what is said stays at the bottom, one cue for
//! each speaker; and what was drawn elsewhere on the picture goes to the top, side by side. Neither
//! place ever has more than two rows: a long line is split into pages, a second conversation goes to
//! the top, and signs take turns.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

/// Repeats of the same words this close together are one cue: an animated sign is one event for
/// each frame, and rounding leaves a gap between them.
const SAME_TEXT_GAP: i64 = 100;
/// Two lines that share the screen for less than this were meant to follow each other.
const OVERLAP_SLIP: i64 = 120;
/// This many plain lines with one start and one end are a list of credits, not people talking.
const CREDITS: usize = 4;
/// The most rows there may be at the bottom, and at the top.
const ROWS: usize = 2;
/// The letters that fit in a row at the player's normal size.
const ROW: usize = 56;
/// The shortest time a page of a long line may be up, and what it gets when there is time.
const PAGE_MIN: i64 = 600;
const PAGE_GOOD: i64 = 2500;
/// The least time a line needs to be read, and what each letter adds up to.
const READ_MIN: i64 = 900;
const READ_LETTER: i64 = 35;
/// The longest a line may be held back for the one before it.
const WAIT_MAX: i64 = 1200;
/// How long a sign is up before others that did not fit get their turn.
const SIGN_TURN: i64 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    /// Speech, and song lines drawn with it.
    Bottom,
    /// A line put at the top so it does not cover the one below.
    Top,
    /// Something drawn on the picture: a sign, a caption, a credit.
    Sign,
}

#[derive(Debug, Clone)]
struct Event {
    start: i64,
    end: i64,
    place: Place,
    /// Put at a spot of its own on the picture.
    placed: bool,
    /// WebVTT cue text.
    text: String,
    /// The words alone, to compare by.
    words: String,
}

/// An ASS script as WebVTT.
pub fn ass_to_vtt(script: &str) -> String {
    render(parse_ass(script))
}

/// A SubRip file as WebVTT; `None` when no cue in it can be read.
pub fn srt_to_vtt(srt: &str) -> Option<String> {
    let events = parse_srt(srt);
    (!events.is_empty()).then(|| render(events))
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

struct Style {
    name: String,
    align: u8,
    italic: bool,
    bold: bool,
}

fn parse_ass(script: &str) -> Vec<Event> {
    let mut height = 288.0;
    let mut styles: Vec<Style> = Vec::new();
    let mut format: Vec<String> = Vec::new();
    let mut events = Vec::new();
    let mut section = String::new();
    for line in script.lines() {
        let line = line.trim_start_matches('\u{feff}').trim_end();
        if line.starts_with('[') {
            section = line.to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim_start();
        match key.trim() {
            "PlayResY" => {
                if let Some(h) = value.trim().parse().ok().filter(|h: &f64| *h > 0.0) {
                    height = h;
                }
            }
            "Format" => {
                format = value
                    .split(',')
                    .map(|f| f.trim().to_ascii_lowercase())
                    .collect();
            }
            "Style" => {
                let get = field(&format, value);
                let align = get("alignment").and_then(|a| a.parse().ok()).unwrap_or(2);
                styles.push(Style {
                    name: get("name").unwrap_or_default().to_owned(),
                    // The older format counts places the way `\a` does.
                    align: if section.contains("v4+") {
                        align
                    } else {
                        old_align(align)
                    },
                    italic: get("italic").is_some_and(|v| v != "0"),
                    bold: get("bold").is_some_and(|v| v != "0"),
                });
            }
            "Dialogue" => {
                let get = field(&format, value);
                let (Some(start), Some(end), Some(text)) = (
                    get("start").and_then(clock),
                    get("end").and_then(clock),
                    get("text"),
                ) else {
                    continue;
                };
                let name = get("style").unwrap_or_default().trim_start_matches('*');
                let style = styles
                    .iter()
                    .find(|s| s.name == name)
                    .or_else(|| styles.iter().find(|s| s.name == "Default"));
                events.extend(ass_event(start, end, text, style, height));
            }
            _ => {}
        }
    }
    events
}

/// Reads a comma-separated line by its column names. The last column keeps its commas.
fn field<'a>(format: &'a [String], line: &'a str) -> impl Fn(&str) -> Option<&'a str> {
    let values: Vec<&str> = line.splitn(format.len().max(1), ',').collect();
    move |name| {
        let at = format.iter().position(|f| f == name)?;
        let value = values.get(at)?;
        Some(if name == "text" { value } else { value.trim() })
    }
}

/// `\a` and the old format's places (1-3 bottom, 5-7 top, 9-11 middle) as `\an` ones.
fn old_align(a: u8) -> u8 {
    match a {
        5..=7 => a + 2,
        9..=11 => a - 5,
        1..=3 => a,
        _ => 2,
    }
}

fn ass_event(start: i64, end: i64, raw: &str, style: Option<&Style>, height: f64) -> Option<Event> {
    let mut align = style.map_or(2, |s| s.align);
    let mut on = [
        style.is_some_and(|s| s.italic),
        style.is_some_and(|s| s.bold),
        false,
    ];
    let mut y = None;
    let mut drawing = false;
    let mut out = Markup::default();
    let mut rest = raw;
    while !rest.is_empty() {
        if let Some((tags, after)) = rest.strip_prefix('{').and_then(|r| r.split_once('}')) {
            for tag in tags.split('\\').skip(1) {
                let tag = tag.trim();
                let number = |name: &str| -> Option<i64> { tag.strip_prefix(name)?.parse().ok() };
                if let Some(a) = number("an").filter(|a| (1..=9).contains(a)) {
                    align = a as u8;
                } else if let Some(a) = number("a") {
                    align = old_align(a.clamp(0, 11) as u8);
                } else if let Some(v) = number("i") {
                    on[0] = v != 0;
                } else if let Some(v) = number("b") {
                    on[1] = v != 0;
                } else if let Some(v) = number("u") {
                    on[2] = v != 0;
                } else if let Some(v) = number("p") {
                    drawing = v != 0;
                } else if let Some(at) = tag
                    .strip_prefix("pos(")
                    .or_else(|| tag.strip_prefix("move("))
                {
                    y = at
                        .split([',', ')'])
                        .nth(1)
                        .and_then(|v| v.trim().parse::<f64>().ok());
                }
            }
            rest = after;
            continue;
        }
        // An opening brace that never closes is text.
        let stop = rest
            .char_indices()
            .skip(1)
            .find(|(_, c)| *c == '{')
            .map_or(rest.len(), |(i, _)| i);
        if !drawing {
            let text = rest[..stop]
                .replace("\\N", "\n")
                .replace("\\n", "\n")
                .replace("\\h", " ");
            out.push(&text, on);
        }
        rest = &rest[stop..];
    }
    let low = match align {
        1..=3 => 0.72,
        4..=6 => 0.85,
        _ => 0.9,
    };
    let place = match (y, align) {
        (Some(y), _) if y / height >= low => Place::Bottom,
        (Some(_), _) | (None, 4..=6) => Place::Sign,
        (None, 7..=9) => Place::Top,
        _ => Place::Bottom,
    };
    event(start, end, place, y.is_some(), out.finish())
}

/// Cue text with its italics, bold and underline as WebVTT writes them.
#[derive(Default)]
struct Markup {
    text: String,
    on: [bool; 3],
}

const TAGS: [char; 3] = ['i', 'b', 'u'];

impl Markup {
    fn push(&mut self, text: &str, want: [bool; 3]) {
        if text.is_empty() {
            return;
        }
        if want != self.on {
            self.close();
            for (tag, _) in TAGS.iter().zip(want).filter(|(_, on)| *on) {
                let _ = write!(self.text, "<{tag}>");
            }
            self.on = want;
        }
        self.text.push_str(&escape(text));
    }

    fn close(&mut self) {
        for (tag, _) in TAGS.iter().zip(self.on).rev().filter(|(_, on)| *on) {
            let _ = write!(self.text, "</{tag}>");
        }
        self.on = [false; 3];
    }

    fn finish(mut self) -> String {
        self.close();
        self.text
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn parse_srt(srt: &str) -> Vec<Event> {
    let srt = srt.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = srt.lines().collect();
    let times: Vec<(usize, i64, i64)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let (start, end) = line.split_once("-->")?;
            let end = end.split_whitespace().next()?;
            Some((i, clock(start.trim())?, clock(end)?))
        })
        .collect();
    let mut events = Vec::new();
    for (n, &(at, start, end)) in times.iter().enumerate() {
        let mut stop = times.get(n + 1).map_or(lines.len(), |next| next.0);
        // The next cue's number sits on the line above its times.
        if stop < lines.len() && stop > at + 1 && is_number(lines[stop - 1]) {
            stop -= 1;
        }
        let raw = lines[at + 1..stop].join("\n");
        let (text, align) = srt_text(&raw);
        let place = match align {
            7..=9 => Place::Top,
            _ => Place::Bottom,
        };
        events.extend(event(start, end, place, false, text));
    }
    events
}

fn is_number(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit())
}

/// A SubRip cue's text for WebVTT, and the place an `{\an8}` in front of it asks for. Italics, bold
/// and underline mean the same in both; every other tag would show as text.
fn srt_text(raw: &str) -> (String, u8) {
    let mut align = 2;
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        if let Some((tags, after)) = rest.strip_prefix("{\\").and_then(|r| r.split_once('}')) {
            if let Some(a) = tags.strip_prefix("an").and_then(|a| a.parse().ok()) {
                align = a;
            }
            rest = after;
            continue;
        }
        if let Some((tag, after)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
            let name = tag.trim_start_matches('/').to_ascii_lowercase();
            if name.starts_with(|c: char| c.is_ascii_alphabetic()) && !tag.contains(['<', '\n']) {
                if matches!(name.as_str(), "i" | "b" | "u") {
                    let _ = write!(out, "<{}>", tag.to_ascii_lowercase());
                }
                rest = after;
                continue;
            }
        }
        match c {
            '<' => out.push_str("&lt;"),
            '&' if !is_entity(rest) => out.push_str("&amp;"),
            _ => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    // `-->` inside a cue would end it.
    (out.replace("-->", "--&gt;"), align)
}

fn is_entity(text: &str) -> bool {
    ["&amp;", "&lt;", "&gt;", "&nbsp;", "&quot;", "&#"]
        .iter()
        .any(|e| text.starts_with(e))
}

/// `H:MM:SS.cc` or `HH:MM:SS,mmm`, in milliseconds.
fn clock(text: &str) -> Option<i64> {
    let (whole, part) = text.split_once(['.', ',']).unwrap_or((text, "0"));
    let mut seconds = 0;
    for unit in whole.split(':') {
        seconds = seconds * 60 + unit.trim().parse::<i64>().ok()?;
    }
    let part: String = part.chars().chain("000".chars()).take(3).collect();
    Some(seconds * 1000 + part.parse::<i64>().ok()?)
}

fn event(start: i64, end: i64, place: Place, placed: bool, text: String) -> Option<Event> {
    // A blank line ends a cue, so none may be inside one.
    let text = text
        .lines()
        .map(str::trim)
        .filter(|l| !plain(l).trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let words = plain(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (end > start && !words.is_empty()).then_some(Event {
        start,
        end,
        place,
        placed,
        text,
        words,
    })
}

/// Cue text without its tags.
fn plain(text: &str) -> String {
    let mut inside = false;
    text.chars()
        .filter(|c| match c {
            '<' => {
                inside = true;
                false
            }
            '>' if inside => {
                inside = false;
                false
            }
            _ => !inside,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn render(events: Vec<Event>) -> String {
    let events = titles_once(credits_up(one_of_each(events)));
    let starts: BTreeSet<i64> = events
        .iter()
        .filter(|e| e.place == Place::Bottom)
        .map(|e| e.start)
        .collect();
    let (bottom, upper): (Vec<Event>, Vec<Event>) = events
        .into_iter()
        .flat_map(|e| {
            let next = starts.range(e.end..).next().copied();
            fit(e, next)
        })
        .partition(|e| e.place == Place::Bottom);
    let (mut bottom, raised) = lanes(bottom);
    let mut upper: Vec<Event> = upper
        .into_iter()
        .chain(raised)
        .filter_map(|e| not_below(e, &bottom))
        .collect();
    upper.sort_by_key(|e| e.start);
    let told: Vec<bool> = upper
        .iter()
        .map(|e| e.place == Place::Sign && (is_told(e, &bottom) || is_told(e, &upper)))
        .collect();
    let mut told = told.into_iter();
    upper.retain(|_| !told.next().unwrap_or(false));
    upper.sort_by_key(|e| e.start);
    for i in 1..bottom.len() {
        let start = bottom[i].start;
        // A long line under several short ones is left alone; only the handover is tidied.
        for earlier in bottom[..i].iter_mut().rev().take(3) {
            let shared = earlier.end - start;
            if shared > 0 && shared <= OVERLAP_SLIP && earlier.start < start {
                earlier.end = start;
            }
        }
    }
    let mut cues: Vec<(i64, i64, &str, String)> = bottom
        .into_iter()
        .map(|e| (e.start, e.end, "", e.text))
        .collect();
    cues.extend(
        top(&upper)
            .into_iter()
            .map(|(start, end, text)| (start, end, " line:0", text)),
    );
    cues.sort_by_key(|c| c.0);

    let mut out = String::from("WEBVTT\n");
    for (start, end, settings, text) in cues {
        let _ = write!(
            out,
            "\n{} --> {}{settings}\n{text}\n",
            stamp(start),
            stamp(end)
        );
    }
    out
}

/// How much of a cue's text is letters on the screen.
fn width(text: &str) -> usize {
    let mut n = 0;
    let mut entity = false;
    for c in plain(text).chars() {
        match c {
            '&' => entity = true,
            ';' if entity => {
                entity = false;
                n += 1;
            }
            _ if entity => {}
            _ => n += 1,
        }
    }
    n
}

/// The rows a cue takes on the screen.
fn rows(text: &str) -> usize {
    text.lines().map(|l| width(l).div_ceil(ROW).max(1)).sum()
}

/// The words of a cue, each with the tags it needs to stand alone.
fn tokens(line: &str, on: &mut Vec<char>) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let open = |on: &[char]| on.iter().map(|t| format!("<{t}>")).collect::<String>();
    let shut = |on: &[char]| {
        on.iter()
            .rev()
            .map(|t| format!("</{t}>"))
            .collect::<String>()
    };
    let mut tags = open(on);
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if let Some((tag, after)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
            let (off, name) = match tag.strip_prefix('/') {
                Some(name) => (true, name),
                None => (false, tag),
            };
            if let Some(t) = name.chars().next().filter(|t| TAGS.contains(t)) {
                if !word.is_empty() {
                    word.push_str(&shut(on));
                }
                if off {
                    on.retain(|x| *x != t);
                } else if !on.contains(&t) {
                    on.push(t);
                }
                if word.is_empty() {
                    tags = open(on);
                } else {
                    word.push_str(&open(on));
                }
            }
            rest = after;
            continue;
        }
        if c.is_whitespace() {
            if !word.is_empty() {
                out.push(join(&[format!("{word}{}", shut(on))]));
                word.clear();
            }
            tags = open(on);
        } else {
            if word.is_empty() {
                word.push_str(&tags);
            }
            word.push(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    if !word.is_empty() {
        out.push(join(&[format!("{word}{}", shut(on))]));
    }
    out
}

/// Words back to a line, without a tag closed and opened again at every space.
fn join(words: &[String]) -> String {
    let mut line = words.join(" ");
    loop {
        let mut next = line.clone();
        for tag in TAGS {
            next = next
                .replace(&format!("<{tag}></{tag}>"), "")
                .replace(&format!("</{tag}> <{tag}>"), " ");
        }
        // `</b></i> <i><b>`: the inner pair is only next to its twin once the outer one is gone.
        for (a, b) in [
            ('i', 'b'),
            ('b', 'i'),
            ('i', 'u'),
            ('u', 'i'),
            ('b', 'u'),
            ('u', 'b'),
        ] {
            next = next.replace(&format!("</{a}></{b}> <{b}><{a}>"), " ");
        }
        if next == line {
            return line;
        }
        line = next;
    }
}

/// Words as cues of at most [`ROWS`] rows, each filled evenly.
fn paged(words: &[String]) -> Vec<String> {
    let size = |w: &[String]| w.iter().map(|w| width(w) + 1).sum::<usize>().max(1) - 1;
    let mut lines: Vec<&[String]> = Vec::new();
    // The narrowest rows that need no more of them: two even rows, not a full one and one word.
    let fewest = wrap(words, ROW, size).len();
    for limit in (12..=ROW).rev() {
        let tried = wrap(words, limit, size);
        if tried.len() > fewest {
            break;
        }
        lines = tried;
    }
    lines
        .chunks(ROWS)
        .map(|c| c.iter().map(|l| join(l)).collect::<Vec<_>>().join("\n"))
        .collect()
}

fn wrap(words: &[String], limit: usize, size: impl Fn(&[String]) -> usize) -> Vec<&[String]> {
    let mut lines = Vec::new();
    let mut from = 0;
    for i in 0..words.len() {
        if i > from && size(&words[from..=i]) > limit {
            lines.push(&words[from..i]);
            from = i;
        }
    }
    if from < words.len() {
        lines.push(&words[from..]);
    }
    lines
}

/// Whether a line is in capitals only.
fn shouted(words: &[String]) -> bool {
    let line = plain(&words.join(" "));
    line.chars().filter(|c| c.is_uppercase()).count() > 1 && !line.chars().any(char::is_lowercase)
}

fn dashed(line: &str) -> bool {
    plain(line)
        .trim_start()
        .starts_with(['-', '\u{2013}', '\u{2014}', '\u{2010}'])
}

/// One event as events that each fit in [`ROWS`] rows. A line that is there twice (two people
/// saying one thing, a title and the same title read out) is written once. What is too long is
/// split like the pages of a book, each for its share of the time, which may run on to the `next`
/// line.
fn fit(mut event: Event, next: Option<i64>) -> Vec<Event> {
    let mut on = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut lines: Vec<(bool, Vec<String>)> = Vec::new();
    for line in event.text.lines() {
        let words = tokens(line, &mut on);
        let key = spoken(plain(line).trim_start_matches(|c: char| !c.is_alphanumeric()));
        if words.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        lines.push((dashed(line), words));
    }
    // The same title over two lines and then once more, broken elsewhere.
    for at in 1..seen.len() {
        if seen[..at].concat() == seen[at..].concat() {
            lines.drain(..at);
            break;
        }
    }
    let speakers = lines.iter().filter(|l| l.0).count();
    if speakers == 1 && lines.len() == 1 && event.text.lines().count() > 1 {
        // Both said it, so there is no "other" one left to tell apart.
        let first = &mut lines[0].1[0];
        for dash in ['-', '\u{2013}', '\u{2014}', '\u{2010}'] {
            *first = first.replacen(dash, "", if dash == '-' { 2 } else { 1 });
        }
        if width(first) == 0 {
            lines[0].1.remove(0);
        }
    }
    let as_is: Vec<String> = lines.iter().map(|l| join(&l.1)).collect();
    let text = as_is.join("\n");
    if rows(&text) <= ROWS {
        return vec![with_text(&event, text)];
    }

    // "PREVIEW" over what somebody says is on the picture, not said.
    if event.place == Place::Bottom {
        let caps = lines.iter().take_while(|l| !l.0 && shouted(&l.1)).count();
        if caps > 0 && caps < lines.len() && !lines[caps..].iter().any(|l| shouted(&l.1)) {
            let text = |lines: &[(bool, Vec<String>)]| {
                let lines: Vec<String> = lines.iter().map(|l| join(&l.1)).collect();
                lines.join("\n")
            };
            let mut sign = with_text(&event, text(&lines[..caps]));
            sign.place = Place::Sign;
            let mut out = fit(with_text(&event, text(&lines[caps..])), next);
            out.push(sign);
            return out;
        }
    }

    let many = lines.len() >= CREDITS;
    let run_on: Vec<String> = lines.iter().flat_map(|l| l.1.clone()).collect();
    let pages: Vec<String> = if speakers > 1 {
        // Each speaker's lines stay together.
        let mut turns: Vec<Vec<String>> = Vec::new();
        for (dash, words) in lines {
            match turns.last_mut() {
                Some(turn) if !dash => turn.extend(words),
                _ => turns.push(words),
            }
        }
        let mut pages: Vec<String> = Vec::new();
        for turn in turns {
            for part in paged(&turn) {
                match pages.last_mut() {
                    Some(last) if rows(last) + rows(&part) <= ROWS => {
                        last.push('\n');
                        last.push_str(&part);
                    }
                    _ => pages.push(part),
                }
            }
        }
        pages
    } else {
        // "Music:" and the name after it are one thing, and the next "Words:" starts another.
        let list = many
            && lines
                .iter()
                .filter(|l| l.1.last().is_some_and(|w| plain(w).ends_with(':')))
                .count()
                > 1;
        let mut words: Vec<String> = Vec::new();
        for (_, line) in lines {
            let label = line.last().is_some_and(|w| plain(w).ends_with(':'));
            if list && label && !words.is_empty() {
                words.push("\u{b7}".to_owned());
            }
            words.extend(line);
        }
        paged(&words)
    };

    let wanted = event.start + PAGE_GOOD * pages.len() as i64;
    if event.place == Place::Bottom && event.end < wanted {
        event.end = next.map_or(wanted, |n| n.min(wanted)).max(event.end);
    }
    let long = event.end - event.start;
    let most = usize::try_from(long / PAGE_MIN).unwrap_or(1).max(1);
    let pages = if speakers > 1 && pages.len() > most {
        // No time to turn a page: the speakers side by side.
        paged(&run_on)
    } else {
        pages
    };
    let all: usize = pages.iter().map(|p| width(p)).sum::<usize>().max(1);
    // A card of text shown on the picture, rather than something said.
    let card = many && speakers < 2 && pages.len() > 1 && event.place == Place::Bottom;
    let mut done = 0;
    let mut at = event.start;
    pages
        .into_iter()
        .map(|page| {
            done += width(&page);
            let mut part = with_text(&event, page);
            part.start = at;
            at = event.start + long * done as i64 / all as i64;
            part.end = at;
            if card {
                part.place = Place::Top;
            }
            part
        })
        .filter(|e| e.end > e.start)
        .collect()
}

fn with_text(event: &Event, text: String) -> Event {
    let words = plain(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Event {
        text,
        words,
        ..event.clone()
    }
}

/// Which lines stay at the bottom when more is said at once than fits there, and which go to the
/// top. A song in Japanese letters by sound goes up before the line that says what it means.
fn lanes(mut events: Vec<Event>) -> (Vec<Event>, Vec<Event>) {
    events.sort_by_key(|e| e.start);
    // One that has been up long enough to read makes room for the next, which is often the rest of
    // the same sentence.
    for i in 1..events.len() {
        let (before, rest) = events.split_at_mut(i);
        let e = &mut rest[0];
        if by_sound(&e.words) {
            continue;
        }
        for o in before.iter_mut().rev().take(8) {
            if o.end <= e.start || e.end <= o.end || rows(&o.text) + rows(&e.text) <= ROWS {
                continue;
            }
            let read = READ_MIN.max(width(&o.text) as i64 * READ_LETTER);
            if e.start - o.start >= read {
                o.end = e.start;
            } else if e.start - o.start > OVERLAP_SLIP {
                // Not quite: the next waits a moment, if that leaves it long enough itself.
                let at = o.start + read;
                if at - e.start <= WAIT_MAX && e.end - at >= READ_MIN {
                    o.end = at;
                    e.start = at;
                }
            }
        }
    }
    events.sort_by_key(|e| e.start);
    let mut order: Vec<usize> = (0..events.len()).collect();
    order.sort_by_key(|&i| (by_sound(&events[i].words), events[i].start));
    let mut stays: Vec<usize> = Vec::new();
    let mut raised = vec![false; events.len()];
    for i in order {
        let e = &events[i];
        let beside: Vec<&Event> = stays
            .iter()
            .map(|&j| &events[j])
            .filter(|o| o.end.min(e.end) - o.start.max(e.start) > OVERLAP_SLIP)
            .collect();
        // The most there is at any moment is there at the start of one of them.
        let most = beside
            .iter()
            .map(|o| o.start.max(e.start))
            .map(|t| {
                beside
                    .iter()
                    .filter(|o| o.start <= t && o.end > t)
                    .map(|o| rows(&o.text))
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0);
        if most > 0 && most + rows(&e.text) > ROWS {
            raised[i] = true;
        } else {
            stays.push(i);
        }
    }
    let mut low = Vec::new();
    let mut high = Vec::new();
    for (i, mut e) in events.into_iter().enumerate() {
        if raised[i] {
            e.place = Place::Top;
            high.push(e);
        } else {
            low.push(e);
        }
    }
    (low, high)
}

/// The title of the next episode, once: a line such as `Next time: "The Hunt"` says what the cards
/// "Next Time" and "The Hunt" beside it do.
fn titles_once(events: Vec<Event>) -> Vec<Event> {
    let key = |text: &str| {
        text.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let full: Vec<(i64, i64, String, String)> = events
        .iter()
        .filter_map(|e| {
            let (before, title) = e.words.split_once(':')?;
            let (before, title) = (key(before), key(title));
            let next = before.starts_with("nexttime") || before.starts_with("nextepisode");
            (next && !title.is_empty()).then_some((e.start, e.end, before, title))
        })
        .collect();
    events
        .into_iter()
        .filter(|e| {
            let own = key(&e.words);
            !full.iter().any(|(start, end, before, title)| {
                e.start < *end && e.end > *start && (own == *before || own == *title)
            })
        })
        .collect()
}

/// Whether a sign's words are part of a longer line that is up for most of the same time: the card
/// "Next Episode", its title, and the line that says both.
fn is_told(sign: &Event, lines: &[Event]) -> bool {
    let key = |text: &str| {
        let words: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        format!(" {} ", words.join(" "))
    };
    let own = key(&sign.words);
    let from = lines.partition_point(|l| l.start < sign.start - 30_000);
    own.len() > 5
        && lines[from..]
            .iter()
            .take_while(|l| l.start < sign.end)
            .filter(|l| {
                let shared = l.end.min(sign.end) - l.start.max(sign.start);
                shared * 2 > sign.end - sign.start
            })
            .any(|l| {
                let line = key(&l.words);
                line.len() > own.len() && line.contains(&own)
            })
}

/// What goes to the top without the lines that are at the bottom all the while.
fn not_below(event: Event, bottom: &[Event]) -> Option<Event> {
    let from = bottom.partition_point(|b| b.start < event.start - 30_000);
    let below: Vec<String> = bottom[from..]
        .iter()
        .take_while(|b| b.start < event.end)
        .filter(|b| {
            let shared = b.end.min(event.end) - b.start.max(event.start);
            shared * 2 > event.end - event.start
        })
        .flat_map(|b| {
            b.text
                .lines()
                .map(|l| spoken(&plain(l)))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut on = Vec::new();
    let kept: Vec<String> = event
        .text
        .lines()
        .map(|l| (spoken(&plain(l)), join(&tokens(l, &mut on))))
        .filter(|(key, _)| !below.contains(key))
        .map(|(_, line)| line)
        .collect();
    (!kept.is_empty()).then(|| with_text(&event, kept.join("\n")))
}

/// Whether this reads as Japanese in our letters: nearly every word made of its syllables.
fn by_sound(words: &str) -> bool {
    let words: Vec<String> = words
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let sounds = words.iter().filter(|w| syllables(w)).count();
    words.len() >= 2 && sounds * 4 >= words.len() * 3
}

fn syllables(word: &str) -> bool {
    let vowel = |c: char| "aeiou\u{101}\u{113}\u{12b}\u{14d}\u{16b}".contains(c);
    let c: Vec<char> = word.chars().collect();
    let mut i = 0;
    while i < c.len() {
        if vowel(c[i]) {
            i += 1;
            continue;
        }
        let begin = i;
        while i < c.len() && !vowel(c[i]) {
            i += 1;
        }
        let run: String = c[begin..i].iter().collect();
        // An "n" may close a syllable, and a doubled letter is a held one.
        let run = if begin > 0 {
            run.strip_prefix('n').unwrap_or(&run)
        } else {
            &run
        };
        if i == c.len() {
            return run.is_empty();
        }
        let first = run.chars().next();
        let held = run.len() > 1 && run.chars().nth(1) == first;
        let run = if held { &run[1..] } else { run };
        let known = [
            "", "k", "s", "t", "n", "h", "m", "y", "r", "w", "g", "z", "d", "b", "p", "f", "j",
            "sh", "ch", "ts", "ky", "gy", "ny", "hy", "my", "ry", "by", "py", "tch",
        ];
        if !known.contains(&run) {
            return false;
        }
    }
    !c.is_empty()
}

/// The same words at the same time, once. What was also drawn as speech stays speech.
fn one_of_each(mut events: Vec<Event>) -> Vec<Event> {
    events.sort_by_key(|e| e.start);
    let mut kept: Vec<Event> = Vec::with_capacity(events.len());
    let mut last: HashMap<String, usize> = HashMap::new();
    for event in events {
        let key = spoken(&event.words);
        if let Some(&at) = last.get(&key) {
            let first = &mut kept[at];
            if event.start <= first.end + SAME_TEXT_GAP {
                first.end = first.end.max(event.end);
                first.place = first.place.min(event.place);
                continue;
            }
        }
        last.insert(key, kept.len());
        kept.push(event);
    }
    kept
}

/// The words with case and punctuation gone: a sign and the line that reads it out often differ
/// only there.
fn spoken(words: &str) -> String {
    let key: String = words
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if key.is_empty() {
        words.to_owned()
    } else {
        key
    }
}

/// Lines that come and go as one, too many to be speech, are a list of credits: a SubRip file has
/// no places to say so with, and a placed list runs down to where speech goes. A line that only
/// happens to be said under such a list has no place of its own, so it stays.
fn credits_up(mut events: Vec<Event>) -> Vec<Event> {
    let mut count: HashMap<(i64, i64), (usize, usize)> = HashMap::new();
    for e in &events {
        let n = count.entry((e.start, e.end)).or_default();
        n.0 += 1;
        n.1 += usize::from(!e.placed && e.place == Place::Bottom);
    }
    for e in events.iter_mut().filter(|e| e.place == Place::Bottom) {
        let (all, spoken) = count[&(e.start, e.end)];
        if (if e.placed { all } else { spoken }) >= CREDITS {
            e.place = Place::Sign;
        }
    }
    events
}

/// One cue for each stretch of time in which the same things are up there. Lines come first; signs
/// and credits get the rows that are left, and take turns when they do not all fit.
fn top(events: &[Event]) -> Vec<(i64, i64, String)> {
    let edges: BTreeSet<i64> = events.iter().flat_map(|e| [e.start, e.end]).collect();
    let edges: Vec<i64> = edges.into_iter().collect();
    let mut out: Vec<(i64, i64, String)> = Vec::new();
    // Events come in order of start, so each step looks only at those that have begun.
    let mut begun = 0;
    let mut open: Vec<usize> = Vec::new();
    // For how long each has been up.
    let mut seen = vec![0i64; events.len()];
    let mut last_up: Vec<usize> = Vec::new();
    for pair in edges.windows(2) {
        let (mut from, to) = (pair[0], pair[1]);
        while begun < events.len() && events[begun].start <= from {
            open.push(begun);
            begun += 1;
        }
        open.retain(|&i| events[i].end > from);
        while from < to && !open.is_empty() {
            let (up, all) = turn(events, &open, &seen, &last_up);
            let left = to - from;
            let until = if all || left < SIGN_TURN * 3 / 2 {
                to
            } else {
                from + SIGN_TURN
            };
            for &i in &up {
                seen[i] += until - from;
            }
            let text = top_text(events, &up);
            last_up = up;
            match out.last_mut() {
                Some(last) if last.1 == from && last.2 == text => last.1 = until,
                // Signs that come up a frame apart: the first few frames take the full set.
                Some(last) if last.1 == from && last.1 - last.0 <= OVERLAP_SLIP => {
                    last.1 = until;
                    last.2 = text;
                }
                Some(last) if last.1 == from && until - from <= OVERLAP_SLIP => last.1 = until,
                _ => out.push((from, until, text)),
            }
            from = until;
        }
    }
    out
}

/// What is up next out of what is `open`, and whether that is all of it.
fn turn(events: &[Event], open: &[usize], seen: &[i64], last: &[usize]) -> (Vec<usize>, bool) {
    // Lines before signs, then what is up now and was not up long enough to read, then what has
    // been up the least.
    let mut order = open.to_vec();
    order.sort_by_key(|&i| {
        let unread = last.contains(&i) && seen[i] < SIGN_TURN;
        // A song by its sound has the meaning below it, so it can give way to a sign in the end.
        let line =
            events[i].place == Place::Top && (seen[i] < SIGN_TURN || !by_sound(&events[i].words));
        (!line, !unread, seen[i], i)
    });
    let mut up: Vec<usize> = Vec::new();
    for i in order {
        up.push(i);
        up.sort_unstable();
        if up.len() > 1 && rows(&top_text(events, &up)) > ROWS {
            up.retain(|&x| x != i);
        }
    }
    let all = up.len() == open.len();
    (up, all)
}

fn top_text(events: &[Event], up: &[usize]) -> String {
    let lines: Vec<&Event> = up
        .iter()
        .map(|&i| &events[i])
        .filter(|e| e.place == Place::Top)
        .collect();
    let mut out: Vec<String> = Vec::new();
    // Two lines keep their shape; more than fit run on.
    let whole: Vec<&str> = lines.iter().map(|e| e.text.as_str()).collect();
    if lines.len() > 1 && rows(&whole.join("\n")) > ROWS {
        let mut words = Vec::new();
        for text in whole {
            for line in text.lines() {
                words.extend(tokens(line, &mut Vec::new()));
            }
        }
        out.push(paged(&words).join("\n"));
    } else {
        out.extend(whole.into_iter().map(str::to_owned));
    }
    let mut signs = String::new();
    for &i in up.iter().filter(|&&i| events[i].place != Place::Top) {
        if !signs.is_empty() {
            // "Music:" and the name after it are one thing.
            signs.push_str(if signs.ends_with(':') {
                " "
            } else {
                " \u{b7} "
            });
        }
        signs.push_str(&events[i].words);
    }
    if !signs.is_empty() {
        out.push(signs);
    }
    out.join("\n")
}

fn stamp(ms: i64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The header and styles of a Naruto Shippuden episode, cut to what is read.
    fn ass(events: &str) -> String {
        format!(
            "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n\n[V4+ Styles]\n\
             Format: Name, Fontname, Fontsize, Bold, Italic, Alignment\n\
             Style: Default,DeschType,65,0,0,2\nStyle: ENG OP,Kurenai,45,-1,0,2\n\
             Style: ENG OP 2,Kurenai,45,-1,0,2\nStyle: JPN OP,Kurenai,45,-1,0,8\n\
             Style: Signs,DeschType,60,-1,0,8\nStyle: Kai Credits,Arial,42,-1,0,1\n\n[Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n{events}"
        )
    }

    fn cues(vtt: &str) -> Vec<String> {
        assert!(vtt.starts_with("WEBVTT\n"));
        vtt.split("\n\n")
            .skip(1)
            .map(|c| c.trim_end().to_owned())
            .collect()
    }

    #[test]
    fn a_line_drawn_many_times_over_itself_is_written_once() {
        let vtt = ass_to_vtt(&ass(
            r"Dialogue: 3,0:00:12.11,0:00:16.57,ENG OP 2,,0,0,0,,{\blur0.3\be1\c&HFFFFFF&}{\blur10}You said if there's light, there are shadow
Dialogue: 3,0:00:12.11,0:00:16.57,ENG OP,,0,0,0,,{\blur0.3\clip(549,1002,1363,1005)\pos(960,1060)\be1}You said if there's light, there are shadow
Dialogue: 3,0:00:12.11,0:00:16.57,ENG OP,,0,0,0,,{\bord0\clip(549,1005,1363,1008)\pos(960,1060)\4a&HFF&}You said if there's light, there are shadow
",
        ));
        assert_eq!(
            cues(&vtt),
            ["00:00:12.110 --> 00:00:16.570\n<b>You said if there's light, there are shadow</b>"]
        );
    }

    #[test]
    fn signs_go_to_the_top_side_by_side_and_speech_stays_below() {
        let vtt = ass_to_vtt(&ass(
            r"Dialogue: 0,0:06:29.66,0:06:32.07,Signs,,0,0,0,,{\an7\pos(300,200)}AUTOPSY ROOM 3
Dialogue: 0,0:06:29.66,0:06:32.07,Signs,,0,0,0,,{\pos(900,300)}SHIZUNE
Dialogue: 1,0:06:29.66,0:06:32.07,Signs,,0,0,0,,{\an7\pos(300,200)}AUTOPSY ROOM 3
Dialogue: 1,0:06:29.66,0:06:32.07,Signs,,0,0,0,,{\pos(900,300)}SHIZUNE
Dialogue: 0,0:06:30.00,0:06:32.00,Default,,0,0,0,,This way, please.
",
        ));
        assert_eq!(
            cues(&vtt),
            [
                "00:06:29.660 --> 00:06:32.070 line:0\nAUTOPSY ROOM 3 · SHIZUNE",
                "00:06:30.000 --> 00:06:32.000\nThis way, please.",
            ]
        );
    }

    #[test]
    fn two_people_talking_at_once_are_both_there() {
        let vtt = ass_to_vtt(&ass(
            "Dialogue: 0,0:00:01.00,0:00:04.00,Default,,0,0,0,,Naruto!
Dialogue: 0,0:00:02.00,0:00:05.00,Default,,0,0,0,,Sasuke!
",
        ));
        assert_eq!(
            cues(&vtt),
            [
                "00:00:01.000 --> 00:00:04.000\nNaruto!",
                "00:00:02.000 --> 00:00:05.000\nSasuke!",
            ]
        );
    }

    #[test]
    fn text_that_opens_with_a_quote_or_another_script_is_read_whole() {
        let vtt = ass_to_vtt(&ass(
            "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,“Hokage” {\\\\i1}遥か{\\\\i0}é\n",
        ));
        assert!(vtt.contains("“Hokage” <i>遥か</i>é"), "{vtt}");
    }

    #[test]
    fn a_line_said_again_later_is_there_again() {
        let vtt = ass_to_vtt(&ass("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,No!
Dialogue: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,No!
"));
        assert_eq!(cues(&vtt).len(), 2);
    }

    #[test]
    fn a_line_that_hands_over_a_few_frames_late_does_not_stack() {
        let vtt = ass_to_vtt(&ass(
            "Dialogue: 0,0:00:01.00,0:00:02.04,Default,,0,0,0,,One.
Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,Two.
",
        ));
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.000\nOne."), "{vtt}");
    }

    #[test]
    fn a_sign_animated_frame_by_frame_is_one_cue() {
        let mut lines = String::new();
        for n in 0..50 {
            let _ = writeln!(
                lines,
                "Dialogue: 0,0:00:01.{:02},0:00:01.{:02},Signs,,0,0,0,,{{\\pos({n},300)}}Konoha",
                n,
                n + 1
            );
        }
        let vtt = ass_to_vtt(&ass(&lines));
        assert_eq!(cues(&vtt), ["00:00:01.000 --> 00:00:01.500 line:0\nKonoha"]);
    }

    #[test]
    fn song_words_above_and_below_keep_their_places() {
        let vtt = ass_to_vtt(&ass(
            "Dialogue: 0,0:00:01.00,0:00:04.00,JPN OP,,0,0,0,,Haruka kanata\nDialogue: 0,0:00:01.00,0:00:04.00,ENG OP,,0,0,0,,Far away\n",
        ));
        assert!(vtt.contains("line:0\n<b>Haruka kanata</b>"), "{vtt}");
        assert!(vtt.contains("04.000\n<b>Far away</b>"), "{vtt}");
    }

    #[test]
    fn a_sign_read_out_loud_is_written_once() {
        let vtt = ass_to_vtt(&ass(
            r"Dialogue: 0,0:22:09.43,0:22:11.14,Signs,,0,0,0,,{\pos(900,300)}AKATSUKI
Dialogue: 0,0:22:09.76,0:22:11.30,Default,,0,0,0,,Akatsuki!
Dialogue: 0,0:22:10.00,0:22:11.30,Default,,0,0,0,,...
",
        ));
        assert_eq!(
            cues(&vtt),
            [
                "00:22:09.430 --> 00:22:11.300\n<b>AKATSUKI</b>",
                "00:22:10.000 --> 00:22:11.300\n...",
            ]
        );
    }

    #[test]
    fn drawings_are_dropped_and_styled_text_survives() {
        let vtt = ass_to_vtt(&ass(
            r"Dialogue: 0,0:00:01.00,0:00:02.00,Signs,,0,0,0,,{\p1}m 0 0 l 100 0 100 100{\p0}
Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\i1}Tom & {odd} Jerry{\i0},\N<ha>, {ok
",
        ));
        assert_eq!(
            cues(&vtt),
            ["00:00:01.000 --> 00:00:02.000\n<i>Tom &amp; Jerry</i>,\n&lt;ha&gt;, {ok"]
        );
    }

    #[test]
    fn a_crowd_of_credits_is_kept_to_a_few_lines() {
        let mut lines = String::new();
        for n in 0..30 {
            let _ = writeln!(lines, "Dialogue: 0,0:00:01.00,0:00:05.00,Kai Credits,,0,0,0,,{{\\pos(400,{})}}Animator number {n}", 100 + n);
        }
        let vtt = ass_to_vtt(&ass(&lines));
        let cues = cues(&vtt);
        assert_eq!(cues.len(), 2, "four seconds, two seconds each: {cues:?}");
        for cue in &cues {
            assert!(rows(cue.split_once('\n').unwrap().1) <= ROWS, "{cue}");
        }
        assert_ne!(
            cues[0].split_once('\n').unwrap().1,
            cues[1].split_once('\n').unwrap().1
        );
    }

    #[test]
    fn a_list_of_credits_that_runs_to_the_bottom_leaves_speech_alone() {
        // Dragon Ball Kai's closing credits: placed down the whole picture, over the song.
        let mut lines = String::from(
            "Dialogue: 0,0:22:21.24,0:22:24.82,Default,,0,0,0,,Anyone who kicks off\n",
        );
        for (y, name) in [
            (225, "HD Production"),
            (244, "Kadota Hidehiko"),
            (802, "Digital"),
            (1000, "Mastering"),
        ] {
            let _ = writeln!(
                lines,
                "Dialogue: 0,0:22:21.24,0:22:24.82,Kai Credits,,0,0,0,,{{\\a1\\pos(170,{y})}}{name}"
            );
        }
        assert_eq!(
            cues(&ass_to_vtt(&ass(&lines))),
            [
                "00:22:21.240 --> 00:22:24.820\nAnyone who kicks off",
                "00:22:21.240 --> 00:22:24.820 line:0\nHD Production · Kadota Hidehiko · Digital · Mastering",
            ]
        );
    }

    #[test]
    fn a_subrip_list_of_credits_leaves_the_song_line_alone() {
        // Pokémon S01E65: fifteen of these at once, over the song.
        let mut srt = String::new();
        for (n, name) in ["Togepi:", "Satomi Koorogi", "Purin", "Mika Kanai"]
            .iter()
            .enumerate()
        {
            let _ = write!(srt, "{n}\n00:22:14,470 --> 00:22:20,480\n{name}\n\n");
        }
        srt.push_str("5\n00:22:16,310 --> 00:22:20,610\nA sate, a sate\n");
        assert_eq!(
            cues(&srt_to_vtt(&srt).unwrap()),
            [
                "00:22:14.470 --> 00:22:20.480 line:0\nTogepi: Satomi Koorogi · Purin · Mika Kanai",
                "00:22:16.310 --> 00:22:20.610\nA sate, a sate",
            ]
        );
    }

    #[test]
    fn subrip_places_and_tags_are_read_not_shown() {
        let vtt = srt_to_vtt("1\r\n00:00:01,000 --> 00:00:02,000\r\n{\\an8}<font color=\"#fff\"><i>Yes, tell us.</i></font>\r\n\r\n2\r\n00:00:01,500 --> 00:00:03,000\r\n3 < 4 & 5\r\n2026\r\n").unwrap();
        assert_eq!(
            cues(&vtt),
            [
                "00:00:01.000 --> 00:00:02.000 line:0\n<i>Yes, tell us.</i>",
                "00:00:01.500 --> 00:00:03.000\n3 &lt; 4 &amp; 5\n2026",
            ]
        );
        assert_eq!(srt_to_vtt("not subtitles"), None);
    }

    /// The cues of a SubRip file made of `(start, end, text)` in seconds.
    fn srt(lines: &[(f64, f64, &str)]) -> Vec<String> {
        let mut file = String::new();
        for (n, (start, end, text)) in lines.iter().enumerate() {
            let t = |s: f64| stamp((s * 1000.0) as i64);
            let _ = write!(file, "{}\n{} --> {}\n{text}\n\n", n + 1, t(*start), t(*end));
        }
        let vtt = srt_to_vtt(&file).unwrap();
        for cue in cues(&vtt) {
            assert!(rows(cue.split_once('\n').unwrap().1) <= ROWS, "{cue}");
        }
        cues(&vtt)
    }

    #[test]
    fn two_people_saying_one_thing_is_one_line() {
        let got = srt(&[(1.0, 3.0, "- Yes, sir!\n- Yes, sir!")]);
        assert_eq!(got, ["00:00:01.000 --> 00:00:03.000\nYes, sir!"]);
        let got = srt(&[(1.0, 3.0, "INUYASHA EXTRA\nInuyasha Extra!")]);
        assert_eq!(got, ["00:00:01.000 --> 00:00:03.000\nINUYASHA EXTRA"]);
        // What they say differs, so both stay.
        let got = srt(&[(1.0, 3.0, "- Yes, sir!\n- No, sir!")]);
        assert!(got[0].ends_with("- Yes, sir!\n- No, sir!"));
    }

    #[test]
    fn a_card_of_text_turns_its_pages_at_the_top() {
        let card = "INUYASHA EXTRA\nCHARACTER PROFILE\n#95 GYU-OH\nA HALF-DEMON WHO IS HUMAN\nDURING THE DAY\nAND A BULL DEMON AT NIGHT.\nHE WANTED TO CREATE\nTHE SHIKON JEWEL\nTO BECOME HUMAN.\nUNTIL NEXT TIME!";
        let got = srt(&[(1.0, 13.0, card)]);
        assert!(got.len() > 1, "{got:?}");
        assert!(got.iter().all(|c| c.contains("line:0")));
        let all: Vec<&str> = got.iter().map(|c| c.split_once('\n').unwrap().1).collect();
        assert_eq!(all.join(" ").replace('\n', " "), card.replace('\n', " "));
    }

    #[test]
    fn a_song_by_its_sound_goes_above_what_it_means() {
        let got = srt(&[
            (1.0, 5.0, "Tatoe hi no naka mizu no naka"),
            (1.0, 5.0, "kusa no naka mori no naka"),
            (1.0, 5.0, "Be it fire, water,\ngrass, or forests..."),
        ]);
        assert_eq!(got.len(), 2, "{got:?}");
        let low = got.iter().find(|c| !c.contains("line:0")).unwrap();
        assert!(low.ends_with("Be it fire, water,\ngrass, or forests..."));
    }

    #[test]
    fn the_rest_of_a_sentence_takes_the_place_of_its_start() {
        for second in [3.0, 1.9] {
            let got = srt(&[
                (1.0, 4.0, "Everyone, calm down.\nWe have nothing to fear"),
                (second, 6.0, "from the Avatar.\nLet's hear"),
            ]);
            assert_eq!(got.len(), 2);
            assert!(got.iter().all(|c| !c.contains("line:0")), "{got:?}");
        }
    }

    #[test]
    fn a_long_speech_is_split_without_losing_a_word() {
        let long = "On a dark day with very little light, you will\nface two choices within a small room. You must\nchoose between pride and betrayal. While the\ndeath-bringer hovers near.";
        let got = srt(&[(1.0, 2.0, long), (9.0, 10.0, "What?")]);
        let all: Vec<&str> = got.iter().map(|c| c.split_once('\n').unwrap().1).collect();
        assert_eq!(
            all[..all.len() - 1].join(" ").replace('\n', " "),
            long.replace('\n', " ")
        );
    }

    #[test]
    fn tags_stay_paired_when_a_line_is_split() {
        let words = tokens("<i><b>one two</b></i> three", &mut Vec::new());
        assert_eq!(words, ["<i><b>one</b></i>", "<i><b>two</b></i>", "three"]);
        assert_eq!(join(&words), "<i><b>one two</b></i> three");
    }

    #[test]
    fn a_title_card_that_a_line_tells_is_not_written_beside_it() {
        let vtt = ass_to_vtt(&ass(
            r#"Dialogue: 0,0:00:01.00,0:00:05.00,Signs,,0,0,0,,{\pos(400,100)}Next Episode
Dialogue: 0,0:00:01.00,0:00:05.00,Signs,,0,0,0,,{\pos(400,300)}The Legacy
Dialogue: 0,0:00:01.00,0:00:05.00,Signs,,0,0,0,,{\pos(400,500)}Ramen Shop
Dialogue: 0,0:00:01.50,0:00:05.00,Default,,0,0,0,,Next episode: "The Legacy"
"#,
        ));
        assert_eq!(vtt.matches("Legacy").count(), 1, "{vtt}");
        assert!(vtt.contains("Ramen Shop"));
    }

    #[test]
    fn a_label_over_speech_goes_to_the_top() {
        let got = srt(&[(
            1.0,
            4.0,
            "PREVIEW\nI've been blessed to accompany\nLord Sesshomaru on his travels.",
        )]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got.iter().any(|c| c.ends_with("line:0\nPREVIEW")),
            "{got:?}"
        );
        assert!(got.iter().any(|c| c.ends_with(
            "00:00:04.000\nI've been blessed to accompany\nLord Sesshomaru on his travels."
        )));
    }

    #[test]
    fn the_next_title_is_written_once() {
        let got = srt(&[
            (1.0, 6.0, "The Hunt"),
            (
                3.0,
                5.0,
                "Next time on Naruto Shippuden: \u{201c}The Hunt\u{201d}",
            ),
            (9.0, 10.0, "The Hunt"),
        ]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].contains("Next time"));
    }
}
