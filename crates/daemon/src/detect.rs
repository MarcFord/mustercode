//! Reads an agent's state from its terminal title and screen.
//!
//! This is the fallback for agents that do not report their state themselves.
//! The rules are data, so a change in an agent's screen needs no new release:
//! a file in the user's `rules` directory replaces the built-in one.
//!
//! The rule format and the way screens are divided are adapted from Herdr
//! (<https://github.com/herdrdev/herdr>, Apache-2.0).

use std::{collections::HashMap, path::Path, sync::OnceLock};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::State;
use regex_lite::Regex;
use serde::Deserialize;

const BUILT_IN: &[(&str, &str)] = &[
    ("claude", include_str!("../rules/claude.toml")),
    ("codex", include_str!("../rules/codex.toml")),
    ("grok", include_str!("../rules/grok.toml")),
    ("opencode", include_str!("../rules/opencode.toml")),
];

pub struct Detector(HashMap<String, Agent>);

/// Compiled when the agent is first seen, because rules take some memory.
struct Agent {
    source: &'static str,
    rules: OnceLock<Vec<Rule>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    rules: Vec<RuleSource>,
}

#[derive(Deserialize)]
struct RuleSource {
    id: String,
    state: State,
    priority: i32,
    region: String,
    /// This screen says nothing about the state, for example a help page.
    #[serde(default)]
    skip_state_update: bool,
    #[serde(flatten)]
    condition: ConditionSource,
}

/// Holds when every listed part holds.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ConditionSource {
    /// Ignores case.
    contains: Vec<String>,
    regex: Vec<String>,
    line_regex: Vec<String>,
    all: Vec<ConditionSource>,
    any: Vec<ConditionSource>,
    not: Vec<ConditionSource>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    State(State),
    /// Only the title says so. Some titles look idle while the agent waits for
    /// an answer.
    IdleTitle,
    /// The screen shows something else for now, such as a help page.
    Unchanged,
    Unknown,
}

struct Rule {
    state: Option<State>,
    priority: i32,
    region: Region,
    condition: Condition,
}

struct Condition {
    contains: Vec<String>,
    regex: Vec<Regex>,
    line_regex: Vec<Regex>,
    all: Vec<Condition>,
    any: Vec<Condition>,
    not: Vec<Condition>,
}

impl Detector {
    /// `overrides` is a directory with files such as `claude.toml`.
    pub fn load(overrides: &Path) -> Self {
        let mut agents = HashMap::new();
        for (agent, source) in BUILT_IN {
            agents.insert(agent.to_string(), Agent { source, rules: OnceLock::new() });
        }
        for entry in std::fs::read_dir(overrides).into_iter().flatten().flatten() {
            let path = entry.path();
            let Some(agent) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if path.extension().is_none_or(|extension| extension != "toml") {
                continue;
            }
            let rules = std::fs::read_to_string(&path).map_err(Into::into).and_then(|s| parse(&s));
            match rules {
                Ok(rules) => {
                    agents.insert(agent.to_owned(), Agent { source: "", rules: rules.into() });
                }
                Err(error) => crate::log(format_args!("ignoring {}: {error:#}", path.display())),
            }
        }
        Self(agents)
    }

    pub fn read(&self, agent: &str, title: &str, screen: &str) -> Reading {
        let Some(agent) = self.0.get(agent) else { return Reading::Unknown };
        let rules =
            agent.rules.get_or_init(|| parse(agent.source).expect("built-in rules are valid"));
        // Many rules look at the same region.
        let mut regions: Vec<(Region, &str, String)> = Vec::new();
        let rule = rules.iter().find(|rule| {
            let known = regions.iter().position(|(region, ..)| *region == rule.region);
            let index = known.unwrap_or_else(|| {
                let text = rule.region.of(title, screen);
                regions.push((rule.region, text, text.to_lowercase()));
                regions.len() - 1
            });
            let (_, text, lower) = &regions[index];
            rule.condition.holds(text, lower)
        });
        match rule {
            Some(Rule { state: Some(State::Idle), region: Region::Title, .. }) => {
                Reading::IdleTitle
            }
            Some(rule) => rule.state.map_or(Reading::Unchanged, Reading::State),
            None => Reading::Unknown,
        }
    }
}

/// Returns the rules with the most important first.
fn parse(source: &str) -> Result<Vec<Rule>> {
    let file: RuleFile = toml::from_str(source)?;
    let mut rules = Vec::new();
    for rule in file.rules {
        let context = || format!("rule {}", rule.id);
        rules.push(Rule {
            state: (!rule.skip_state_update).then_some(rule.state),
            priority: rule.priority,
            region: Region::parse(&rule.region).with_context(context)?,
            condition: Condition::compile(&rule.condition).with_context(context)?,
        });
    }
    rules.sort_by_key(|rule| std::cmp::Reverse(rule.priority));
    Ok(rules)
}

impl Condition {
    fn compile(source: &ConditionSource) -> Result<Self> {
        let regexes = |list: &[String]| -> Result<Vec<Regex>> {
            Ok(list.iter().map(|pattern| Regex::new(pattern)).collect::<Result<_, _>>()?)
        };
        let nested = |list: &[ConditionSource]| -> Result<Vec<Self>> {
            list.iter().map(Self::compile).collect()
        };
        Ok(Self {
            contains: source.contains.iter().map(|text| text.to_lowercase()).collect(),
            regex: regexes(&source.regex)?,
            line_regex: regexes(&source.line_regex)?,
            all: nested(&source.all)?,
            any: nested(&source.any)?,
            not: nested(&source.not)?,
        })
    }

    fn holds(&self, text: &str, lower: &str) -> bool {
        self.contains.iter().all(|part| lower.contains(part))
            && self.regex.iter().all(|regex| regex.is_match(text))
            && self.line_regex.iter().all(|regex| text.lines().any(|line| regex.is_match(line)))
            && self.all.iter().all(|condition| condition.holds(text, lower))
            && (self.any.is_empty() || self.any.iter().any(|c| c.holds(text, lower)))
            && !self.not.iter().any(|condition| condition.holds(text, lower))
    }
}

/// The part of the terminal a rule looks at.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Region {
    Title,
    Screen,
    /// The first or last lines that are not blank.
    Top(usize),
    Bottom(usize),
    AfterLastRule,
    /// Claude Code draws its prompt between two horizontal rules.
    PromptBox,
    LastLineAbovePromptBox,
    /// Codex marks its prompt with "›".
    AfterLastPrompt,
    BeforeCurrentPrompt,
    ScreenWithoutPrompt,
}

impl Region {
    fn parse(name: &str) -> Result<Self> {
        if let Some((name, count)) = name.strip_suffix(')').and_then(|name| name.split_once('(')) {
            let count = count.parse()?;
            return match name {
                "top_non_empty_lines" => Ok(Self::Top(count)),
                "bottom_non_empty_lines" => Ok(Self::Bottom(count)),
                _ => bail!("unknown region {name}"),
            };
        }
        Ok(match name {
            "osc_title" => Self::Title,
            "whole_recent" => Self::Screen,
            "after_last_horizontal_rule" => Self::AfterLastRule,
            "prompt_box_body" => Self::PromptBox,
            "last_non_empty_above_prompt_box" => Self::LastLineAbovePromptBox,
            "after_last_prompt_marker" => Self::AfterLastPrompt,
            "before_current_prompt_marker" => Self::BeforeCurrentPrompt,
            "whole_recent_without_current_prompt_marker" => Self::ScreenWithoutPrompt,
            _ => bail!("unknown region {name}"),
        })
    }

    fn of<'a>(self, title: &'a str, screen: &'a str) -> &'a str {
        let lines = Lines::new(screen);
        match self {
            Self::Title => title,
            Self::Screen => screen,
            Self::Top(count) => {
                let last = lines.filled().take(count).last();
                lines.slice(0, last.map_or(0, |index| index + 1))
            }
            Self::Bottom(count) => {
                let first = lines.filled().rev().take(count).last();
                lines.slice(first.unwrap_or(lines.len()), lines.len())
            }
            Self::AfterLastRule => {
                let rule = lines.rules().next_back();
                lines.slice(rule.map_or(0, |index| index + 1), lines.len())
            }
            Self::PromptBox => {
                let mut rules = lines.rules().rev();
                let bottom = rules.next();
                match (rules.next(), bottom) {
                    (Some(top), Some(bottom)) => lines.slice(top + 1, bottom),
                    _ => "",
                }
            }
            Self::LastLineAbovePromptBox => {
                let end = lines.rules().rev().nth(1).unwrap_or(lines.len());
                let last = lines.filled().rev().find(|index| *index < end);
                last.map_or("", |index| lines.slice(index, index + 1).trim_end_matches('\n'))
            }
            Self::AfterLastPrompt => {
                let prompt = lines.last_prompt();
                lines.slice(prompt.map_or(0, |index| index + 1), lines.len())
            }
            Self::BeforeCurrentPrompt => {
                lines.slice(0, lines.current_prompt().unwrap_or(lines.len()))
            }
            Self::ScreenWithoutPrompt => {
                if lines.current_prompt().is_some() {
                    ""
                } else {
                    screen
                }
            }
        }
    }
}

struct Lines<'a> {
    text: &'a str,
    /// Each line, with the position where it starts.
    lines: Vec<(usize, &'a str)>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Self {
        let mut start = 0;
        let lines = text
            .split_inclusive('\n')
            .map(|line| {
                let item = (start, line.trim_end_matches('\n'));
                start += line.len();
                item
            })
            .collect();
        Self { text, lines }
    }

    fn len(&self) -> usize {
        self.lines.len()
    }

    fn slice(&self, from: usize, to: usize) -> &'a str {
        let start = |index: usize| self.lines.get(index).map_or(self.text.len(), |line| line.0);
        &self.text[start(from)..start(to).max(start(from))]
    }

    fn filled(&self) -> impl DoubleEndedIterator<Item = usize> {
        (0..self.len()).filter(|index| !self.lines[*index].1.trim().is_empty())
    }

    fn rules(&self) -> impl DoubleEndedIterator<Item = usize> {
        (0..self.len()).filter(|index| self.lines[*index].1.trim_start().starts_with("───"))
    }

    fn last_prompt(&self) -> Option<usize> {
        self.lines.iter().rposition(|(_, line)| *line == "›" || line.starts_with("› "))
    }

    /// The last prompt, unless there is output below it.
    fn current_prompt(&self) -> Option<usize> {
        let prompt = self.last_prompt()?;
        let answered =
            self.lines[prompt + 1..].iter().any(|(_, line)| line.starts_with(['•', '■', '✗', '✓']));
        (!answered).then_some(prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(detector: &Detector, agent: &str, title: &str, screen: &str) -> Option<State> {
        match detector.read(agent, title, screen) {
            Reading::State(state) => Some(state),
            Reading::IdleTitle => Some(State::Idle),
            _ => None,
        }
    }

    fn state(agent: &str, title: &str, screen: &str) -> Option<State> {
        read(&Detector::load(Path::new("/nonexistent")), agent, title, screen)
    }

    // Copied from Claude Code 2.1.354.
    const CLAUDE_IDLE: &str = "\
● Done.

──────────────────────────────
❯ Try \"edit <filepath> to…\"
──────────────────────────────
  ⏵⏵ accept edits on (shift+tab to cycle)
";
    const CLAUDE_APPROVAL: &str = "\
● Update(main.go)

──────────────────────────────
 Edit file
 main.go

 Do you want to make this edit to main.go?
 ❯ 1. Yes
   2. No

 tab to amend · ctrl+x r to report unwanted prompt · esc to cancel
";
    const CLAUDE_TRUST: &str = "\
──────────────────────────────
 Trust this folder?
 ❯ No, exit
   Yes, I trust this folder
 enter to confirm · esc to cancel
";

    #[test]
    fn claude() {
        assert_eq!(state("claude", "✳ Claude Code", CLAUDE_IDLE), Some(State::Idle));
        assert_eq!(state("claude", "◐ Fix greeting", CLAUDE_IDLE), Some(State::Working));
        assert_eq!(state("claude", "✳ Claude Code", CLAUDE_TRUST), Some(State::NeedsYou));
        assert_eq!(state("claude", "✳ Fix greeting", CLAUDE_APPROVAL), Some(State::NeedsYou));
        assert_eq!(state("claude", "", "$ ls\n"), None);
    }

    /// Prints how long it takes to read a state. Run it like the one in `terminal.rs`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn speed() {
        let detector = Detector::load(Path::new("/nonexistent"));
        let output = "  Some output of an agent that fills the screen, with words.\n".repeat(50);
        for (agent, screen) in
            [("claude", output.clone() + CLAUDE_IDLE), ("codex", output.clone() + "› \n")]
        {
            detector.read(agent, "", &screen);
            let start = std::time::Instant::now();
            for _ in 0..1000 {
                detector.read(agent, "", &screen);
            }
            println!("one {agent} state: {:?}", start.elapsed() / 1000);
        }
    }

    #[test]
    fn codex_and_others() {
        assert_eq!(state("codex", "⠋ project", "› \n"), Some(State::Working));
        assert_eq!(state("codex", "Action Required", ""), Some(State::NeedsYou));
        assert_eq!(state("grok", "fix - grok", ""), Some(State::Idle));
        assert_eq!(state("opencode", "", "△ Permission required"), Some(State::NeedsYou));
        assert_eq!(state("unheard-of", "", "anything"), None);
    }

    #[test]
    fn built_in_rules_are_valid() {
        for (agent, source) in BUILT_IN {
            assert!(!parse(source).unwrap().is_empty(), "{agent}");
        }
    }

    #[test]
    fn regions() {
        let screen = "a\n\n───\nin box\n───\n\nlast\n";
        let of = |name: &str| Region::parse(name).unwrap().of("title", screen);
        assert_eq!(of("osc_title"), "title");
        assert_eq!(of("top_non_empty_lines(1)"), "a\n");
        assert_eq!(of("bottom_non_empty_lines(1)"), "last\n");
        assert_eq!(of("prompt_box_body"), "in box\n");
        assert_eq!(of("last_non_empty_above_prompt_box"), "a");
        assert_eq!(of("after_last_horizontal_rule"), "\nlast\n");
        assert!(Region::parse("nowhere").is_err());
    }

    #[test]
    fn user_rules_replace_built_in_ones() {
        let dir = tempfile::tempdir().unwrap();
        let rule = "[[rules]]\nid='x'\nstate='working'\npriority=1\nregion='whole_recent'\ncontains=['BUSY']";
        std::fs::write(dir.path().join("claude.toml"), rule).unwrap();
        std::fs::write(dir.path().join("codex.toml"), "not toml [").unwrap();
        let detector = Detector::load(dir.path());
        assert_eq!(read(&detector, "claude", "", "busy"), Some(State::Working));
        assert_eq!(read(&detector, "codex", "Action Required", ""), Some(State::NeedsYou));
    }
}
