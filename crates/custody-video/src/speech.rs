//! What was said, by a speech model in a jailed process of its own, and what in it looks like
//! it should not leave the building. Both are suggestions to a person, who reads and listens.

use crate::ffmpeg::{self, Audio, Limits};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// How much is taken out before and after a chosen word, in seconds: the model's times are
/// only so good. From the measurement in `bench/speech`.
pub const PAD_BEFORE: f64 = 0.2;
pub const PAD_AFTER: f64 = 0.2;

/// What the model is given: one channel at this rate.
const HEARD: Audio = Audio {
    rate: 16_000,
    channels: 1,
};

/// A word and when it was said, in seconds from the start of the file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub from: f64,
    pub to: f64,
    pub text: String,
}

/// `whisper-cli` of whisper.cpp and one of its models.
#[derive(Clone, Debug)]
pub struct Transcriber {
    pub program: PathBuf,
    pub model: PathBuf,
}

impl Transcriber {
    /// What is said in `source`, using `scratch`, a folder that only this run writes to.
    pub fn words(&self, source: &Path, scratch: &Path, limits: Limits) -> Result<Vec<Word>> {
        let info = ffmpeg::probe(source)?;
        anyhow::ensure!(
            info.audio.is_some() || !info.has_sound,
            "the sound track of this file cannot be read"
        );
        if info.audio.is_none() {
            return Ok(Vec::new());
        }
        // The model's program only ever sees samples written here, never the evidence file.
        let wave = scratch.join("sound.wav");
        write_wave(source, &wave, limits)?;
        let said = scratch.join("said");
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let mut command = ffmpeg::command(&self.program, limits);
        command
            .arg("-m")
            .arg(&self.model)
            .arg("-f")
            .arg(&wave)
            .arg("-of")
            .arg(&said)
            .args(["-l", "en", "-ojf", "-np", "-ng", "-t", &threads.to_string()])
            .stdout(Stdio::null());
        ffmpeg::confine(
            &mut command,
            &[&self.program, &self.model],
            Some(&scratch.join("said.json")),
        )?;
        ffmpeg::run(command, limits)?;
        let json = std::fs::read(scratch.join("said.json")).context("nothing was written out")?;
        parse(&json)
    }
}

fn write_wave(source: &Path, target: &Path, limits: Limits) -> Result<()> {
    let mut data = Vec::new();
    ffmpeg::samples(source, HEARD, limits, |piece| {
        data.extend(piece.iter().flat_map(|s| s.to_le_bytes()));
        Ok(())
    })?;
    let size = u32::try_from(data.len()).context("too much sound")?;
    let rate = HEARD.rate.to_le_bytes();
    let mut file = std::fs::File::create(target)?;
    // A WAV header for 16-bit PCM, one channel.
    file.write_all(b"RIFF")?;
    file.write_all(&size.saturating_add(36).to_le_bytes())?;
    file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
    file.write_all(&rate)?;
    file.write_all(&(HEARD.rate * 2).to_le_bytes())?;
    file.write_all(b"\x02\0\x10\0data")?;
    file.write_all(&size.to_le_bytes())?;
    file.write_all(&data)?;
    Ok(())
}

#[derive(Deserialize)]
struct Said {
    transcription: Vec<Segment>,
}

#[derive(Deserialize)]
struct Segment {
    #[serde(default)]
    tokens: Vec<Token>,
}

#[derive(Deserialize)]
struct Token {
    text: String,
    offsets: Option<Offsets>,
}

#[derive(Deserialize)]
struct Offsets {
    from: i64,
    to: i64,
}

/// Words from whisper.cpp's full JSON: a token that begins with a space begins a word.
pub fn parse(json: &[u8]) -> Result<Vec<Word>> {
    // A token can hold part of a character, so the file need not be valid UTF-8 everywhere.
    let said: Said = serde_json::from_str(&String::from_utf8_lossy(json))
        .context("what was written out is not as expected")?;
    let mut words: Vec<Word> = Vec::new();
    for segment in said.transcription {
        let mut open = false;
        for token in segment.tokens {
            // Markers such as `[_BEG_]` and `[_TT_50]` are no speech.
            if token.text.starts_with("[_") {
                continue;
            }
            let Some(at) = token.offsets else {
                continue;
            };
            let (from, to) = (at.from as f64 / 1000.0, at.to as f64 / 1000.0);
            match words.last_mut() {
                Some(word) if open && !token.text.starts_with(' ') => {
                    word.text.push_str(&token.text);
                    word.to = word.to.max(to);
                }
                _ => words.push(Word {
                    from,
                    to,
                    text: token.text.trim().to_string(),
                }),
            }
            open = true;
        }
    }
    words.retain(|w| w.text.chars().any(char::is_alphanumeric));
    Ok(words)
}

/// Why a stretch of words is suggested for taking out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    Phone,
    Number,
    DateOfBirth,
    Date,
    Address,
    Name,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Suggestion {
    /// The first and last word, by their places in the transcript.
    pub first: usize,
    pub last: usize,
    pub why: Why,
}

/// A word without its punctuation, in small letters.
fn bare(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// How many digits a word stands for; none if it is not a number.
fn digits(word: &str) -> usize {
    let bare = bare(word);
    let written = bare.chars().filter(char::is_ascii_digit).count();
    if written > 0
        && bare
            .chars()
            .all(|c| c.is_ascii_digit() || "-.()".contains(c))
    {
        return written;
    }
    match bare.as_str() {
        "zero" | "oh" | "one" | "two" | "three" | "four" | "five" | "six" | "seven" | "eight"
        | "nine" => 1,
        "ten" | "eleven" | "twelve" | "thirteen" | "fourteen" | "fifteen" | "sixteen"
        | "seventeen" | "eighteen" | "nineteen" | "twenty" | "thirty" | "forty" | "fifty"
        | "sixty" | "seventy" | "eighty" | "ninety" => 2,
        "double" | "triple" => 1,
        _ => 0,
    }
}

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const ORDINALS: [&str; 22] = [
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
    "twentieth",
    "thirtieth",
    "thirty",
];

fn day(word: &str) -> bool {
    let bare = bare(word);
    let number = bare.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &bare[number.len()..];
    let written = matches!(number.parse::<u32>(), Ok(1..=31))
        && matches!(suffix, "" | "st" | "nd" | "rd" | "th");
    let spoken = bare.rsplit('-').next().unwrap_or(&bare);
    written
        || ORDINALS.contains(&spoken)
        || digits(word) == 2 && !bare.starts_with(char::is_numeric)
}

/// `12/04/1985` and the like.
fn written_date(word: &str) -> bool {
    let bare = bare(word);
    let parts: Vec<&str> = bare.split(['/', '-']).collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| (1..=4).contains(&p.len()) && p.chars().all(|c| c.is_ascii_digit()))
}

const STREETS: [&str; 19] = [
    "street",
    "st",
    "avenue",
    "ave",
    "road",
    "rd",
    "drive",
    "dr",
    "lane",
    "boulevard",
    "blvd",
    "court",
    "way",
    "place",
    "circle",
    "highway",
    "terrace",
    "parkway",
    "close",
];

/// Words after which a capitalised word is most often someone's name.
const TITLES: [&str; 12] = [
    "mr",
    "mrs",
    "ms",
    "miss",
    "mister",
    "officer",
    "sergeant",
    "detective",
    "lieutenant",
    "deputy",
    "doctor",
    "named",
];

/// Capitalised words that are not names.
const NOT_NAMES: [&str; 14] = [
    "i",
    "i'm",
    "i'll",
    "i've",
    "i'd",
    "ok",
    "okay",
    "god",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];

/// Phone numbers and other long numbers, dates, street addresses and names in a transcript.
/// Rules, not a model: they miss things, and what they miss is measured in `bench/speech`.
pub fn suggest(words: &[Word]) -> Vec<Suggestion> {
    let plain: Vec<String> = words.iter().map(|w| bare(&w.text)).collect();
    let n = words.len();
    let mut found = Vec::new();
    let mut add = |first, last, why| found.push(Suggestion { first, last, why });

    // Long numbers.
    let mut i = 0;
    while i < n {
        let (mut j, mut count) = (i, 0);
        while j < n && digits(&words[j].text) > 0 && !written_date(&words[j].text) {
            count += digits(&words[j].text);
            j += 1;
        }
        if count >= 5 {
            let why = match count {
                7 | 10 | 11 => Why::Phone,
                _ => Why::Number,
            };
            add(i, j - 1, why);
        }
        i = j.max(i + 1);
    }

    // Dates, and whether they are of a birth.
    let birth_before = |i: usize| {
        let near = &plain[i.saturating_sub(7)..i];
        near.iter().any(|w| {
            matches!(
                w.as_str(),
                "born" | "birth" | "birthday" | "birthdate" | "dob"
            )
        })
    };
    for i in 0..n {
        let (mut first, mut last) = (i, i);
        if written_date(&words[i].text) {
        } else if MONTHS.contains(&plain[i].as_str()) {
            if i + 1 < n && day(&words[i + 1].text) {
                last = i + 1;
            } else if i >= 2 && plain[i - 1] == "of" && day(&words[i - 2].text) {
                first = i - 2;
            } else if plain[i] == "may" || plain[i] == "march" {
                continue;
            }
            while first > 0 && day(&words[first - 1].text) {
                first -= 1;
            }
            while last + 1 < n && digits(&words[last + 1].text) > 0 {
                last += 1;
            }
        } else if birth_before(i) && digits(&words[i].text) == 4 {
        } else {
            continue;
        }
        let why = match birth_before(first) {
            true => Why::DateOfBirth,
            false => Why::Date,
        };
        add(first, last, why);
    }

    // A number, a few words and a kind of street.
    for i in 1..n {
        if !STREETS.contains(&plain[i].as_str()) {
            continue;
        }
        let Some(number) = (i.saturating_sub(5)..i).find(|j| digits(&words[*j].text) > 0) else {
            continue;
        };
        let mut first = number;
        while first > 0 && digits(&words[first - 1].text) > 0 {
            first -= 1;
        }
        let mut last = i;
        if i + 2 < n && matches!(plain[i + 1].as_str(), "apartment" | "apt" | "unit") {
            last = i + 2;
        }
        add(first, last, Why::Address);
    }

    // Names: what follows a title or "my name is", and capitalised words inside a sentence.
    let capital = |i: usize| {
        words[i]
            .text
            .trim_start_matches(|c: char| !c.is_alphanumeric())
            .starts_with(char::is_uppercase)
            && !NOT_NAMES.contains(&plain[i].as_str())
            && !MONTHS.contains(&plain[i].as_str())
    };
    let starts_sentence = |i: usize| {
        i == 0 || {
            let before = &words[i - 1].text;
            before.ends_with(['.', '?', '!']) && !TITLES.contains(&plain[i - 1].as_str())
        }
    };
    let introduced = |i: usize| {
        i >= 1
            && (TITLES.contains(&plain[i - 1].as_str())
                || i >= 2 && plain[i - 1] == "is" && plain[i - 2] == "name"
                || plain[i - 1] == "name's")
    };
    let mut i = 0;
    while i < n {
        if !(capital(i) && (introduced(i) || !starts_sentence(i))) {
            // What follows "my name is" is taken whatever its letters.
            if i >= 2 && plain[i - 1] == "is" && plain[i - 2] == "name" {
                add(i, i, Why::Name);
            }
            i += 1;
            continue;
        }
        let mut last = i;
        while last + 1 < n && capital(last + 1) && !starts_sentence(last + 1) {
            last += 1;
        }
        add(i, last, Why::Name);
        i = last + 1;
    }

    found.sort_by_key(|s| (s.first, s.last));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Vec<Word> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, w)| Word {
                from: i as f64,
                to: i as f64 + 0.5,
                text: w.into(),
            })
            .collect()
    }

    fn suggested(text: &str) -> Vec<(String, Why)> {
        let words = said(text);
        suggest(&words)
            .iter()
            .map(|s| {
                let text: Vec<&str> = words[s.first..=s.last].iter().map(|w| &*w.text).collect();
                (text.join(" "), s.why)
            })
            .collect()
    }

    fn found(text: &str, part: &str, why: Why) -> bool {
        suggested(text).iter().any(|(t, w)| t == part && *w == why)
    }

    #[test]
    fn what_should_not_leave_the_building_is_suggested() {
        assert!(found("call me on 555-0134 tonight", "555-0134", Why::Phone));
        assert!(found(
            "it's five five five, oh one three four, okay",
            "five five five, oh one three four,",
            Why::Phone
        ));
        assert!(found(
            "I was born on March 4th, 1985.",
            "March 4th, 1985.",
            Why::DateOfBirth
        ));
        assert!(found(
            "date of birth 03/04/1985 sir",
            "03/04/1985",
            Why::DateOfBirth
        ));
        assert!(found(
            "we met on the fourth of June",
            "fourth of June",
            Why::Date
        ));
        assert!(found(
            "he lives at 42 Maple Street now",
            "42 Maple Street",
            Why::Address
        ));
        assert!(found("my name is dana okafor", "dana", Why::Name));
        assert!(found(
            "Talk to Officer Reyes about it",
            "Officer Reyes",
            Why::Name
        ));
    }

    #[test]
    fn ordinary_speech_is_left_alone() {
        for text in [
            "I may go there one day.",
            "They march on and I wait for two of them.",
            "Okay. Stop right there. Show me your hands.",
        ] {
            assert_eq!(suggested(text), [], "{text}");
        }
    }

    #[test]
    fn words_are_put_together_from_tokens() {
        let json = br#"{"transcription":[{"tokens":[
            {"text":"[_BEG_]","offsets":{"from":0,"to":0}},
            {"text":" Good","offsets":{"from":100,"to":420}},
            {"text":" even","offsets":{"from":430,"to":600}},
            {"text":"ing","offsets":{"from":600,"to":800}},
            {"text":".","offsets":{"from":800,"to":810}},
            {"text":" ,","offsets":{"from":900,"to":910}}]}]}"#;
        let words = parse(json).unwrap();
        let text: Vec<&str> = words.iter().map(|w| &*w.text).collect();
        assert_eq!(text, ["Good", "evening."]);
        assert_eq!((words[1].from, words[1].to), (0.43, 0.81));
    }
}
