//! Prints issues, merge requests and pipelines.

use mustercode_protocol::{Checks, Discussion, Place, Standing, Topic};

use crate::safe;

fn line(text: &str) -> String {
    safe(text).replace(['\n', '\t'], " ")
}

pub fn print_topics(topics: &[Topic]) {
    for Topic { id, title, author, standing, labels, .. } in topics {
        let standing = match standing {
            Standing::Open => String::new(),
            other => format!("[{}] ", other.label()),
        };
        let labels =
            if labels.is_empty() { String::new() } else { format!("  ({})", labels.join(", ")) };
        println!(
            "{:>6}  {standing}{}  {}{}",
            id.to_string(),
            line(title),
            line(author),
            line(&labels)
        );
    }
}

pub fn print_discussion(found: &Discussion) {
    let Topic { id, title, author, standing, url, .. } = &found.topic;
    println!("{id} {}\n{}, by {}\n{}", line(title), standing.label(), line(author), line(url));
    if let Some(merge) = &found.merge {
        println!("{} into {}", line(&merge.from), line(&merge.into));
        if let Some(obstacle) = &merge.obstacle {
            println!("Cannot be merged now: {}", line(obstacle));
        }
        print_checks(&merge.checks);
    }
    println!("\n{}", safe(found.text.trim()));
    if found.cut {
        println!("\nThere are more comments than these.");
    }
    for thread in &found.threads {
        let place = match &thread.place {
            Some(Place { path, line: Some(at) }) => format!(" on {}:{at}", line(path)),
            Some(Place { path, line: None }) => format!(" on {}", line(path)),
            None => String::new(),
        };
        let resolved = if thread.resolved == Some(true) { " (resolved)" } else { "" };
        for post in &thread.posts {
            println!("\n--- {}{place}{resolved}\n{}", line(&post.author), safe(post.text.trim()));
        }
    }
}

pub fn print_checks(checks: &Checks) {
    match checks.state {
        Some(state) => println!("Pipeline: {}", state.label()),
        None => println!("Pipeline: none"),
    }
    for check in &checks.list {
        let group = check.group.as_ref().map(|group| format!("{} / ", line(group)));
        let id = check.id.as_ref().map(|id| format!("  [{}]", line(id)));
        let (group, id) = (group.unwrap_or_default(), id.unwrap_or_default());
        println!("  {:<9} {group}{}{id}", check.state.label(), line(&check.name));
    }
}
