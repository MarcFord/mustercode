//! Splits a patch into the parts that the user accepts or rejects.

use std::ops::Range;

/// A line in the old or the new version of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub old: bool,
    pub number: usize,
}

/// One "@@" part of a patch. It holds only where its text is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// Which of the patch's files it is in.
    pub file: usize,
    header: Range<usize>,
    body: Range<usize>,
    pub first: Line,
    pub last: Line,
    /// Stays the same when only its place in the file changes.
    pub hash: u64,
}

pub fn split(patch: &str) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut files = 0;
    let mut header = 0..0;
    let mut in_header = false;
    let (mut old, mut new) = (0, 0);
    let mut start = 0;
    for line in patch.split_inclusive('\n') {
        let range = start..start + line.len();
        start = range.end;
        // Lines of a file always begin with a sign, so these are not theirs.
        if line.starts_with("diff --git ") {
            files += 1;
            header = range;
            in_header = true;
        } else if let Some(numbers) = line.strip_prefix("@@ ") {
            in_header = false;
            (old, new) = first_lines(numbers);
            let none = Line { old: false, number: 0 };
            parts.push(Part {
                file: files - usize::from(files > 0),
                header: header.clone(),
                body: range,
                first: none,
                last: none,
                hash: hash(name(&patch[header.clone()])),
            });
        } else if in_header {
            header.end = range.end;
        } else if let Some(part) = parts.last_mut() {
            part.body.end = range.end;
            part.hash = hash_more(part.hash, line);
            let sign = line.as_bytes()[0];
            if matches!(sign, b'+' | b'-') {
                let old_side = sign == b'-';
                part.last = Line { old: old_side, number: if old_side { old } else { new } };
                if part.first.number == 0 {
                    part.first = part.last;
                }
            }
            old += usize::from(matches!(sign, b' ' | b'-'));
            new += usize::from(matches!(sign, b' ' | b'+'));
        }
    }
    parts
}

impl Part {
    /// A patch with nothing but this part.
    pub fn patch(&self, patch: &str) -> String {
        let (header, body) = (&patch[self.header.clone()], &patch[self.body.clone()]);
        let is = |kind: &str| header.lines().any(|line| line.starts_with(kind));
        if is("new file mode") || is("deleted file mode") {
            return format!("{header}{body}");
        }
        // Without a new name or mode, which are not part of this change.
        let new = name(header);
        format!("--- {}\n+++ {new}\n{body}", new.replacen("b/", "a/", 1))
    }

    /// Where to look for it in the new version of the file.
    pub fn first_new_line(&self, patch: &str) -> usize {
        let Some(body) = patch.get(self.body.clone()) else { return 1 };
        let mut lines = body.lines();
        let (_, first) = first_lines(lines.next().unwrap_or_default().trim_start_matches("@@ "));
        (first + lines.take_while(|line| line.starts_with(' ')).count()).max(1)
    }

    /// Whether a line of its file is in it.
    pub fn holds(&self, patch: &str, line: Line) -> bool {
        let body = &patch[self.body.clone()];
        let Some((numbers, lines)) = body.split_once('\n') else { return false };
        let (old, new) = first_lines(numbers.trim_start_matches("@@ "));
        let (first, other) = if line.old { (old, '+') } else { (new, '-') };
        let count = lines.lines().filter(|l| !l.starts_with([other, '\\'])).count();
        (first..first + count).contains(&line.number)
    }
}

/// The new name of the file, as git writes it.
fn name(header: &str) -> &str {
    header.lines().find_map(|line| line.strip_prefix("+++ ")).unwrap_or_default()
}

/// Reads "-1,2 +3,4 @@".
fn first_lines(numbers: &str) -> (usize, usize) {
    let mut fields = numbers.split(' ').map(|field| {
        let number = field.trim_start_matches(['-', '+']).split(',').next();
        number.and_then(|number| number.parse().ok()).unwrap_or(0)
    });
    (fields.next().unwrap_or(0), fields.next().unwrap_or(0))
}

fn hash(text: &str) -> u64 {
    hash_more(0xcbf2_9ce4_8422_2325, text)
}

/// FNV-1a. It is saved, so it must not change between versions.
fn hash_more(hash: u64, text: &str) -> u64 {
    text.bytes().fold(hash, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "\
diff --git a/old.rs b/new.rs
similarity index 90%
rename from old.rs
rename to new.rs
--- a/old.rs
+++ b/new.rs
@@ -1,3 +1,3 @@
 one
-two
+2
 three
@@ -20,2 +20,3 @@ fn x() {
 a
+-- @@ not a part
 b
diff --git a/pic.png b/pic.png
Binary files a/pic.png and b/pic.png differ
diff --git a/n b/n
new file mode 100644
--- /dev/null
+++ b/n
@@ -0,0 +1 @@
+x
\\ No newline at end of file
";

    #[test]
    fn finds_the_parts() {
        let parts = split(PATCH);
        assert_eq!(parts.iter().map(|part| part.file).collect::<Vec<_>>(), [0, 0, 2]);
        assert_eq!(parts[0].first, Line { old: true, number: 2 });
        assert_eq!(parts[0].last, Line { old: false, number: 2 });
        assert_eq!(parts[1].first, Line { old: false, number: 21 });
        assert!(parts[1].holds(PATCH, Line { old: false, number: 22 }));
        assert!(!parts[1].holds(PATCH, Line { old: true, number: 22 }));
        assert!(!parts[1].holds(PATCH, Line { old: false, number: 3 }));
        assert_eq!(parts.iter().map(|p| p.first_new_line(PATCH)).collect::<Vec<_>>(), [2, 21, 1]);
        assert_eq!(split(""), []);
    }

    #[test]
    fn a_part_does_not_rename_its_file() {
        let parts = split(PATCH);
        let first = "--- a/new.rs\n+++ b/new.rs\n@@ -1,3 +1,3 @@\n one\n-two\n+2\n three\n";
        assert_eq!(parts[0].patch(PATCH), first);
        let new = parts[2].patch(PATCH);
        assert!(new.starts_with("diff --git a/n b/n\nnew file mode 100644\n"));
        assert!(new.ends_with("+x\n\\ No newline at end of file\n"));
    }

    #[test]
    fn a_part_is_known_by_what_it_changes() {
        let moved = PATCH.replace("@@ -1,3 +1,3 @@", "@@ -5,3 +7,3 @@");
        assert_eq!(split(PATCH)[0].hash, split(&moved)[0].hash);
        let changed = PATCH.replace("+2", "+3");
        assert_ne!(split(PATCH)[0].hash, split(&changed)[0].hash);
        assert_ne!(split(PATCH)[0].hash, split(&PATCH.replace("new.rs", "x.rs"))[0].hash);
    }
}
