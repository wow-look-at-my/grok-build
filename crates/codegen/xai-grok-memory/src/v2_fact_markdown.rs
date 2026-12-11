//! Topic Markdown as rows, and rows as topic Markdown.

/// How a fact is drawn in its topic file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FactStyle {
    /// One `- ` list item. Its later lines are indented under it.
    Bullet,
    /// Text drawn as it is: a paragraph, a table, a fenced block.
    Block,
}

impl FactStyle {
    pub(crate) fn as_sql(self) -> &'static str {
        match self {
            Self::Bullet => "bullet",
            Self::Block => "block",
        }
    }

    pub(crate) fn from_sql(value: &str) -> Self {
        if value == "block" {
            Self::Block
        } else {
            Self::Bullet
        }
    }

    /// The style of a statement that has no file form yet.
    pub(crate) fn of_statement(statement: &str) -> Self {
        let first = statement.trim_start();
        if is_fence(first) || first.starts_with('|') {
            Self::Block
        } else {
            Self::Bullet
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedSection {
    /// Empty for the text before the first heading.
    pub(crate) heading: String,
    pub(crate) level: u8,
    pub(crate) facts: Vec<(String, FactStyle)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedTopic {
    pub(crate) title: Option<String>,
    pub(crate) summary: String,
    pub(crate) sections: Vec<ParsedSection>,
}

struct TopicParser {
    topic: ParsedTopic,
    block: Option<(String, FactStyle)>,
    in_fence: bool,
}

impl TopicParser {
    fn end_block(&mut self) {
        let Some((text, style)) = self.block.take() else {
            return;
        };
        let text = text.trim_end();
        if text.trim().is_empty() {
            return;
        }
        if let Some(section) = self.topic.sections.last_mut() {
            section.facts.push((text.to_owned(), style));
        }
    }

    fn push_line(&mut self, line: &str) {
        let line = line.trim_end();
        match &mut self.block {
            Some((text, _)) => {
                text.push('\n');
                text.push_str(line);
            }
            None => self.block = Some((line.to_owned(), FactStyle::Block)),
        }
    }

    fn has_no_text(&self) -> bool {
        self.block.is_none()
            && self.topic.sections.len() == 1
            && self
                .topic
                .sections
                .iter()
                .all(|section| section.facts.is_empty())
    }

    fn line(&mut self, line: &str) {
        let fence = is_fence(line.trim_start());
        if self.in_fence {
            self.push_line(line);
            self.in_fence = !fence;
            return;
        }
        if fence {
            // A fence at the left margin is not part of the list item before it.
            if !line.starts_with(char::is_whitespace)
                && matches!(self.block, Some((_, FactStyle::Bullet)))
            {
                self.end_block();
            }
            self.push_line(line);
            self.in_fence = true;
            return;
        }
        if line.trim().is_empty() {
            self.end_block();
            return;
        }
        if let Some((level, heading)) = heading(line) {
            self.end_block();
            if level == 1 && self.topic.title.is_none() && self.has_no_text() {
                self.topic.title = Some(heading);
                return;
            }
            self.topic.sections.push(ParsedSection {
                heading,
                level,
                facts: Vec::new(),
            });
            return;
        }
        if let Some(rest) = bullet(line) {
            self.end_block();
            self.block = Some((rest.to_owned(), FactStyle::Bullet));
            return;
        }
        self.push_line(line);
    }
}

fn is_fence(line: &str) -> bool {
    line.starts_with("```") || line.starts_with("~~~")
}

fn heading(line: &str) -> Option<(u8, String)> {
    let level = line.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = line.get(level..)?.strip_prefix([' ', '\t'])?;
    let text = rest.trim().trim_end_matches('#').trim();
    (!text.is_empty()).then(|| (level as u8, text.to_owned()))
}

/// The text of a list item that starts at the left margin.
pub(crate) fn bullet(line: &str) -> Option<&str> {
    ["- ", "* ", "+ "]
        .iter()
        .find_map(|marker| line.strip_prefix(marker))
        .map(str::trim_start)
}

/// A first block that reads as the one-line description of the topic.
fn is_summary(text: &str, style: FactStyle) -> bool {
    style == FactStyle::Block
        && !is_fence(text)
        && !text.starts_with('|')
        && !text.starts_with('>')
        && !text.starts_with("<!--")
}

/// Reads topic Markdown. Every line that holds text lands in the title, the summary, a
/// heading or a fact.
pub(crate) fn parse_topic(text: &str) -> ParsedTopic {
    let mut parser = TopicParser {
        topic: ParsedTopic {
            title: None,
            summary: String::new(),
            sections: vec![ParsedSection {
                heading: String::new(),
                level: 2,
                facts: Vec::new(),
            }],
        },
        block: None,
        in_fence: false,
    };
    for line in text.lines() {
        parser.line(line);
    }
    parser.end_block();
    let mut topic = parser.topic;
    if let Some(lead) = topic.sections.first_mut()
        && lead
            .facts
            .first()
            .is_some_and(|(text, style)| is_summary(text, *style))
    {
        topic.summary = lead.facts.remove(0).0;
    }
    topic
}

/// Draws one topic. A section with no fact is left out.
pub(crate) fn render_topic(title: &str, summary: &str, sections: &[ParsedSection]) -> String {
    let mut out = format!("# {}\n", title.trim());
    let summary = summary.trim();
    if !summary.is_empty() {
        out.push('\n');
        out.push_str(summary);
        out.push('\n');
    }
    for section in sections {
        if section.facts.is_empty() {
            continue;
        }
        out.push('\n');
        if !section.heading.is_empty() {
            out.push_str(&"#".repeat(usize::from(section.level.clamp(1, 6))));
            out.push(' ');
            out.push_str(&section.heading);
            out.push('\n');
        }
        let mut previous = None;
        for (statement, style) in &section.facts {
            let in_list = previous == Some(FactStyle::Bullet) && *style == FactStyle::Bullet;
            if previous.is_some() && !in_list {
                out.push('\n');
            }
            match style {
                FactStyle::Block => out.push_str(statement),
                FactStyle::Bullet => {
                    for (index, line) in statement.lines().enumerate() {
                        if index == 0 {
                            out.push_str("- ");
                        } else {
                            out.push('\n');
                            if !line.starts_with(char::is_whitespace) {
                                out.push_str("  ");
                            }
                        }
                        out.push_str(line);
                    }
                }
            }
            out.push('\n');
            previous = Some(*style);
        }
    }
    out
}

/// A statement with every run of white space as one space, in lowercase. Facts with the
/// same key say the same thing.
pub(crate) fn statement_key(statement: &str) -> String {
    statement
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPIC: &str = "# Build\n\nHow the workspace builds.\n\nLead text.\n\n## Commands\n- \
        `cargo check` compiles one crate.\n- A long item\n  that goes on.\n\n```sh\ncargo \
        test\n\n# not a heading\n```\n\n### Flags\n| flag | use |\n| --- | --- |\n| -p | one \
        crate |\n";

    #[test]
    fn a_topic_reads_into_a_title_a_summary_and_facts() {
        let topic = parse_topic(TOPIC);
        assert_eq!(topic.title.as_deref(), Some("Build"));
        assert_eq!(topic.summary, "How the workspace builds.");
        let headings: Vec<_> = topic
            .sections
            .iter()
            .map(|section| (section.heading.as_str(), section.level, section.facts.len()))
            .collect();
        assert_eq!(headings, [("", 2, 1), ("Commands", 2, 3), ("Flags", 3, 1)]);
        assert_eq!(
            topic.sections[1].facts[1],
            ("A long item\n  that goes on.".to_owned(), FactStyle::Bullet)
        );
        assert_eq!(topic.sections[1].facts[2].1, FactStyle::Block);
        assert!(topic.sections[1].facts[2].0.contains("# not a heading"));
    }

    #[test]
    fn a_drawn_topic_reads_back_as_the_same_rows() {
        let topic = parse_topic(TOPIC);
        let drawn = render_topic(
            topic.title.as_deref().unwrap(),
            &topic.summary,
            &topic.sections,
        );
        assert_eq!(drawn, TOPIC);
        assert_eq!(parse_topic(&drawn), topic);
    }

    #[test]
    fn a_file_with_no_title_keeps_all_its_text() {
        let topic = parse_topic("plain line\n\n- item\n# Late heading\nmore\n");
        assert_eq!(topic.title, None);
        assert_eq!(topic.summary, "plain line");
        assert_eq!(topic.sections[0].facts.len(), 1);
        assert_eq!(topic.sections[1].heading, "Late heading");
        assert_eq!(topic.sections[1].level, 1);
        assert_eq!(topic.sections[1].facts[0].0, "more");
    }

    #[test]
    fn a_new_statement_with_more_lines_is_drawn_under_its_item() {
        let section = ParsedSection {
            heading: "Notes".to_owned(),
            level: 2,
            facts: vec![("first\nsecond".to_owned(), FactStyle::Bullet)],
        };
        let drawn = render_topic("T", "S.", &[section]);
        assert_eq!(drawn, "# T\n\nS.\n\n## Notes\n- first\n  second\n");
        let read = parse_topic(&drawn);
        assert_eq!(
            statement_key(&read.sections[1].facts[0].0),
            statement_key("first\nsecond")
        );
    }
}
