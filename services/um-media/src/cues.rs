//! Subtitle events to the few lines a player should show at once.
//!
//! A styled (ASS) track is a drawing, not a transcript: one line is drawn several times over itself
//! for its outline, glow and color sweep, and a sign or a name in the credits is placed on the
//! picture where the original is. WebVTT made of it word for word has neither the layers nor the
//! places, so every copy and every credit lands in one pile at the bottom. In one library an opening
//! song line was drawn 47 times.
//!
//! So: the same words at the same time are one cue; what is said stays at the bottom, one cue for
//! each speaker; and what was drawn elsewhere on the picture goes to the top, side by side.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

/// Repeats of the same words this close together are one cue: an animated sign is one event for
/// each frame, and rounding leaves a gap between them.
const SAME_TEXT_GAP: i64 = 100;
/// Two lines that share the screen for less than this were meant to follow each other.
const OVERLAP_SLIP: i64 = 120;
/// This many plain lines with one start and one end are a list of credits, not people talking.
const CREDITS: usize = 4;
/// How much text the signs of one moment may take: about three lines.
const SIGNS_MAX: usize = 140;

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
    let events = credits_up(one_of_each(events));
    let (mut bottom, upper): (Vec<Event>, Vec<Event>) =
        events.into_iter().partition(|e| e.place == Place::Bottom);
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

/// One cue for each stretch of time in which the same things are up there.
fn top(events: &[Event]) -> Vec<(i64, i64, String)> {
    let edges: BTreeSet<i64> = events.iter().flat_map(|e| [e.start, e.end]).collect();
    let edges: Vec<i64> = edges.into_iter().collect();
    let mut out: Vec<(i64, i64, String)> = Vec::new();
    // Events come in order of start, so each step looks only at those that have begun.
    let mut begun = 0;
    let mut open: Vec<usize> = Vec::new();
    for pair in edges.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        while begun < events.len() && events[begun].start <= from {
            open.push(begun);
            begun += 1;
        }
        open.retain(|&i| events[i].end > from);
        if open.is_empty() {
            continue;
        }
        let now: Vec<&Event> = open.iter().map(|&i| &events[i]).collect();
        let text = top_text(&now);
        match out.last_mut() {
            Some(last) if last.1 == from && last.2 == text => last.1 = to,
            // Signs that come up a frame apart: the first few frames take the full set.
            Some(last) if last.1 == from && last.1 - last.0 <= OVERLAP_SLIP => {
                last.1 = to;
                last.2 = text;
            }
            Some(last) if last.1 == from && to - from <= OVERLAP_SLIP => last.1 = to,
            _ => out.push((from, to, text)),
        }
    }
    out
}

fn top_text(now: &[&Event]) -> String {
    let lines = now.iter().filter(|e| e.place == Place::Top).count();
    let mut out: Vec<String> = Vec::new();
    let mut signs = String::new();
    for event in now {
        // One or two lines keep their shape; more than that are a list like any other.
        if event.place == Place::Top && lines <= 2 {
            out.push(event.text.clone());
            continue;
        }
        if signs.is_empty() {
            signs.push_str(&event.words);
        } else if signs.chars().count() + event.words.chars().count() < SIGNS_MAX {
            // "Music:" and the name after it are one thing.
            signs.push_str(if signs.ends_with(':') { " " } else { " · " });
            signs.push_str(&event.words);
        }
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
            ["00:00:01.000 --> 00:00:02.000\n<i>Tom &amp;  Jerry</i>,\n&lt;ha&gt;, {ok"]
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
        assert_eq!(cues.len(), 1);
        assert!(cues[0].lines().nth(1).unwrap().chars().count() <= SIGNS_MAX + 3);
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
}
