//! Checks what the subtitle conversion puts on screen, over real files:
//!   cargo run --example cuecheck -- <list file of .srt/.ass paths> [how many of the worst to print]
//! With CUES_OUT=<folder> the converted tracks are written there.
//! For each moment it counts the rows at the bottom and at the top, and looks for the same line
//! twice and for words of the original that are in no cue.

use std::collections::{BTreeSet, HashMap};

/// Characters to a row at the default size on a 16:9 screen, about.
const ROW: usize = 60;

struct Cue {
    start: i64,
    end: i64,
    top: bool,
    text: String,
}

fn ms(t: &str) -> i64 {
    let p: Vec<i64> = t
        .split([':', '.'])
        .map(|x| x.parse().unwrap_or(0))
        .collect();
    ((p[0] * 60 + p[1]) * 60 + p[2]) * 1000 + p[3]
}

fn cues(vtt: &str) -> Vec<Cue> {
    vtt.split("\n\n")
        .filter_map(|block| {
            let (head, text) = block.trim_start_matches('\n').split_once('\n')?;
            let (start, rest) = head.split_once(" --> ")?;
            let (end, set) = rest.split_once(' ').unwrap_or((rest, ""));
            Some(Cue {
                start: ms(start),
                end: ms(end),
                top: set.contains("line:0"),
                text: text.trim_end().to_owned(),
            })
        })
        .collect()
}

fn plain(text: &str) -> String {
    let mut inside = false;
    text.chars()
        .filter(|c| {
            match c {
                '<' => inside = true,
                '>' if inside => {
                    inside = false;
                    return false;
                }
                _ => {}
            }
            !inside
        })
        .collect()
}

fn rows(text: &str) -> usize {
    plain(text)
        .lines()
        .map(|l| l.chars().count().div_ceil(ROW).max(1))
        .sum()
}

fn key(text: &str) -> String {
    plain(text)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// What is spoken: `(start, end, text)` of each line with no place of its own on the picture.
fn said(raw: &str, ass: bool) -> Vec<(i64, i64, String)> {
    if ass {
        return raw
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.strip_prefix("Dialogue: ")?.splitn(10, ',').collect();
                let t = f.get(9)?;
                if ["\\pos", "\\move", "\\p1", "\\an", "\\a", "\\p0"]
                    .iter()
                    .any(|x| t.contains(x))
                {
                    return None;
                }
                let mut text = String::new();
                let mut depth = false;
                for c in t
                    .replace("\\N", " ")
                    .replace("\\n", " ")
                    .replace("\\h", " ")
                    .chars()
                {
                    match c {
                        '{' => depth = true,
                        '}' => depth = false,
                        _ if !depth => text.push(c),
                        _ => {}
                    }
                }
                Some((ms(&format!("{}0", f[1])), ms(&format!("{}0", f[2])), text))
            })
            .collect();
    }
    raw.replace('\r', "")
        .split("\n\n")
        .filter_map(|b| {
            let (head, text) = b.split_once(" --> ")?;
            let start = head.lines().last()?.replace(',', ".");
            let (end, text) = text.split_once('\n')?;
            let end = end.split_whitespace().next()?.replace(',', ".");
            let mut spoken = String::new();
            let mut tag = false;
            for c in text.chars() {
                match c {
                    '{' => tag = true,
                    '}' => tag = false,
                    _ if !tag => spoken.push(c),
                    _ => {}
                }
            }
            Some((ms(&start), ms(&end), plain(&spoken)))
        })
        .collect()
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let list = std::fs::read_to_string(args.next().expect("a list of files")).expect("the list");
    let show: usize = args.next().and_then(|n| n.parse().ok()).unwrap_or(10);
    // rows at the bottom, rows at the top, all -> how many tracks reach it and for how long
    let mut totals: HashMap<(&str, usize), (usize, i64)> = HashMap::new();
    let mut worst: Vec<(usize, String, String)> = Vec::new();
    let (mut tracks, mut twice) = (0, 0);
    let (mut lines, mut lost, mut quick) = (0, 0, 0);
    let mut losses: Vec<String> = Vec::new();
    let mut doubles: Vec<String> = Vec::new();
    for path in list.lines() {
        let Ok(raw) = std::fs::read(path) else {
            continue;
        };
        let raw = String::from_utf8_lossy(&raw);
        let vtt = if path.ends_with(".ass") {
            um_media::cues::ass_to_vtt(&raw)
        } else {
            um_media::cues::srt_to_vtt(&raw).unwrap_or_default()
        };
        if let Ok(dir) = std::env::var("CUES_OUT") {
            let name = std::path::Path::new(path).with_extension("vtt");
            let name = name.file_name().unwrap_or_default();
            let _ = std::fs::write(std::path::Path::new(&dir).join(name), &vtt);
        }
        tracks += 1;
        let cues = cues(&vtt);
        for (start, end, text) in said(&raw, path.ends_with(".ass")) {
            let near: std::collections::HashSet<String> = cues
                .iter()
                .filter(|c| c.start < end + 300 && c.end > start - 300)
                .flat_map(|c| words(&plain(&c.text)))
                .collect();
            let gone: Vec<String> = words(&text)
                .into_iter()
                .filter(|w| !near.contains(w))
                .collect();
            lines += 1;
            if !gone.is_empty() && end > start {
                lost += 1;
                if losses.len() < show {
                    losses.push(format!("{}s {gone:?} of {text:?}", start / 1000));
                }
            }
        }
        for c in &cues {
            if c.end - c.start < 700 && rows(&c.text) == 2 {
                quick += 1;
            }
        }
        let edges: Vec<i64> = cues
            .iter()
            .flat_map(|c| [c.start, c.end])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut time: HashMap<(&str, usize), i64> = HashMap::new();
        let mut bad = (0, String::new());
        let mut doubled = false;
        for w in edges.windows(2) {
            let on: Vec<&Cue> = cues
                .iter()
                .filter(|c| c.start <= w[0] && c.end > w[0])
                .collect();
            let low: usize = on.iter().filter(|c| !c.top).map(|c| rows(&c.text)).sum();
            let high: usize = on.iter().filter(|c| c.top).map(|c| rows(&c.text)).sum();
            for (what, n) in [("bottom", low), ("top", high), ("all", low + high)] {
                *time.entry((what, n)).or_default() += w[1] - w[0];
            }
            let mut keys = BTreeSet::new();
            let again = on
                .iter()
                .flat_map(|c| c.text.lines())
                .find(|l| !key(l).is_empty() && !keys.insert(key(l)));
            if let Some(l) = again.filter(|_| !doubled) {
                doubled = true;
                if doubles.len() < show {
                    let on: Vec<&str> = on.iter().map(|c| c.text.as_str()).collect();
                    doubles.push(format!("{l:?} in {on:?}"));
                }
            }
            let score = low.max(high) * 10 + low + high;
            if score > bad.0 && w[1] - w[0] > 80 {
                let text = on
                    .iter()
                    .map(|c| format!("{}{}", if c.top { "^" } else { "_" }, c.text))
                    .collect::<Vec<_>>()
                    .join(" | ")
                    .replace('\n', " // ");
                bad = (
                    score,
                    format!("{}s low {low} top {high}: {text}", w[0] / 1000),
                );
            }
        }
        twice += usize::from(doubled);
        for (k, t) in time {
            let e = totals.entry(k).or_default();
            e.0 += 1;
            e.1 += t;
        }
        worst.push((bad.0, path.to_owned(), bad.1));
    }
    println!("{tracks} tracks, {twice} with the same line twice at once");
    let mut keys: Vec<_> = totals.keys().copied().collect();
    keys.sort();
    for k in keys.iter().filter(|k| k.1 > 1) {
        let (n, t) = totals[k];
        println!(
            "  {} rows {:<6} in {n:>4} tracks, {:>6}s",
            k.1,
            k.0,
            t / 1000
        );
    }
    println!("  {lines} spoken lines, {lost} missing a word; {quick} two-row cues up under 0.7s");
    for l in &losses {
        println!("  lost: {}", l.chars().take(260).collect::<String>());
    }
    for d in &doubles {
        println!("  twice: {}", d.chars().take(260).collect::<String>());
    }
    worst.sort_by_key(|w| std::cmp::Reverse(w.0));
    for (_, path, text) in worst.iter().take(show) {
        let name = path.rsplit('/').next().unwrap_or(path);
        println!("{name}\n    {}", text.chars().take(420).collect::<String>());
    }
}
