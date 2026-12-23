//! Times and logs as the forges write them.

use std::sync::OnceLock;

use regex_lite::Regex;

/// Seconds since 1970 from "2026-12-22T18:05:42.119Z". Both use UTC here.
pub fn seconds(time: &str) -> u64 {
    let numbers: Vec<i64> = time
        .get(..19)
        .unwrap_or_default()
        .split(['-', 'T', ':'])
        .filter_map(|part| part.parse().ok())
        .collect();
    let [year, month, day, hour, minute, second] = numbers[..] else { return 0 };
    // Counts years from March, so that a leap day comes last.
    let (year, month) = if month < 3 { (year - 1, month + 9) } else { (year, month - 3) };
    let days = 365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day;
    let seconds = (days - 719_469) * 86_400 + hour * 3600 + minute * 60 + second;
    u64::try_from(seconds).unwrap_or(0)
}

/// Removes colours, times and the markers of sections from a job's log.
pub fn clean_log(log: &str, cut: bool) -> String {
    static NOISE: OnceLock<[Regex; 3]> = OnceLock::new();
    let [time, escape, section] = NOISE.get_or_init(|| {
        [
            r"^\u{feff}?\d{4}-\d\d-\d\dT[\d:.]+Z (?:[0-9a-f]{2}[OE][+ ])?",
            r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|.)",
            r"section_(?:start|end):\d+:[^\r\n]*",
        ]
        .map(|pattern| Regex::new(pattern).expect("a valid pattern"))
    });
    let mut clean = String::new();
    // The first line can have lost its start.
    for line in log.lines().skip(usize::from(cut)) {
        let line = time.replace(line, "");
        let line = escape.replace_all(&line, "");
        // A section's title can follow its marker.
        let line = line.trim_end_matches('\r');
        let line = match section.find(line) {
            Some(marker) if line[marker.end()..].trim().is_empty() => continue,
            Some(marker) => &line[marker.end()..],
            None => line,
        };
        // A progress bar writes over its line, and only its last state counts.
        let line = line.rsplit('\r').next().unwrap_or_default();
        clean.extend(line.chars().filter(|c| !c.is_control() || *c == '\t'));
        clean.push('\n');
    }
    clean
}

/// Removes what a browser would not show. Templates are full of it, and it could
/// tell an agent something that the user does not see.
pub fn visible(text: &str) -> String {
    let mut shown = String::new();
    let mut rest = text;
    while let Some((before, hidden)) = rest.split_once("<!--") {
        shown += before;
        rest = hidden.split_once("-->").map_or("", |(_, after)| after);
    }
    (shown + rest).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times() {
        assert_eq!(seconds("1970-01-01T00:00:00Z"), 0);
        assert_eq!(seconds("2024-02-29T12:00:01.5Z"), 1_709_208_001);
        assert_eq!(seconds("2026-12-22T18:05:42Z"), 1_797_962_742);
        assert_eq!((seconds(""), seconds("yesterday")), (0, 0));
    }

    #[test]
    fn hidden_text_is_removed() {
        assert_eq!(visible("a <!-- x\n--> b<!---->\n"), "a  b");
        assert_eq!(visible("a --> <!-- never ends"), "a -->");
    }

    #[test]
    fn logs_lose_their_noise() {
        let gitlab = "half a line\n\
            2026-12-23T00:46:11.945494Z 00O section_end:1797986771:step_script\r\x1b[0K\n\
            2026-12-23T00:46:11.9Z 00O+section_start:1797986771:clean\r\x1b[0K\x1b[36;1mCleaning\x1b[0;m\n\
            2026-12-23T00:46:12.3Z 01E \x1b[31;1mERROR: Job failed\x1b[0;m\n";
        assert_eq!(clean_log(gitlab, true), "Cleaning\nERROR: Job failed\n");
        let github = "\u{feff}2026-12-22T18:05:42.1234567Z ##[error]bad\n10%\r100%\n\ta\x07\n";
        assert_eq!(clean_log(github, false), "##[error]bad\n100%\n\ta\n");
    }
}
