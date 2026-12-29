//! The Open threads, `open.md`, as the Steward tick and Needs you both read
//! them. A question's section starts at the first heading that names its
//! `id`, indented or not, and ends at the next heading of any level. The Day
//! shift answers it there: text after an `Answer:` label, or the first
//! nonblank line after an empty one.
//!
//! Each operation reads the text once for the whole set of questions, and
//! keeps only those questions' states, so a large document costs no more
//! than one pass.

use std::collections::{HashMap, HashSet};

use crate::steward::output::Question;

/// Append a section for each of `questions` that no heading in `open` names
/// yet, in their order: its heading, its text and an empty `Answer:`. The
/// text already in `open` is kept byte for byte, duplicates and all. Each
/// appended section is read as the Day shift will read it, so a question
/// whose text carries a heading for a later question's `id` gives that one
/// its place.
pub(in crate::steward) fn add_missing(open: &mut String, questions: &[Question]) {
    use std::fmt::Write;

    let mut scan = Scan::new(questions.iter().map(|question| question.id.as_str()));
    scan.read(open);
    for question in questions {
        if scan.state(&question.id) == Some(State::Missing) {
            let start = open.len();
            let _ = writeln!(
                open,
                "\n## {}\n\n{}\n\nAnswer:",
                question.id, question.question
            );
            scan.read(&open[start..]);
        }
    }
}

/// Which of `ids` the Day shift has answered in `open`, each under the
/// first heading that names it. A question with no heading is unanswered.
pub(super) fn answered<'a>(open: &str, ids: impl IntoIterator<Item = &'a str>) -> HashSet<&'a str> {
    let mut scan = Scan::new(ids);
    scan.read(open);
    scan.ids
        .into_iter()
        .filter(|(_, state)| *state == State::Answered)
        .map(|(id, _)| id)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// No heading names it yet.
    Missing,
    /// Its section has started, with no answer in it so far.
    Unanswered,
    Answered,
}

/// One reading of the Open threads, for the questions asked about.
struct Scan<'a> {
    ids: HashMap<&'a str, State>,
    /// The questions whose first section is the one being read, while it
    /// has no answer.
    section: Vec<&'a str>,
    /// Whether that section's `Answer:` label had nothing after it, so its
    /// next nonblank line is the answer.
    after_label: bool,
}

impl<'a> Scan<'a> {
    fn new(ids: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            ids: ids.into_iter().map(|id| (id, State::Missing)).collect(),
            section: Vec::new(),
            after_label: false,
        }
    }

    fn state(&self, id: &str) -> Option<State> {
        self.ids.get(id).copied()
    }

    /// Read `text`, which continues what was read before from the start of
    /// a line.
    fn read(&mut self, text: &str) {
        for line in text.lines() {
            let line = line.trim();
            if let Some(title) = heading(line) {
                self.section.clear();
                self.after_label = false;
                for word in words(&title.to_lowercase()) {
                    if let Some((&id, state)) = self.ids.get_key_value(word)
                        && *state == State::Missing
                    {
                        self.ids.insert(id, State::Unanswered);
                        self.section.push(id);
                    }
                }
            } else if self.section.is_empty() {
                continue;
            } else if self.after_label {
                if !line.is_empty() {
                    self.mark_answered();
                }
            } else if let Some(text) = answer_text(line) {
                if text.is_empty() {
                    self.after_label = true;
                } else {
                    self.mark_answered();
                }
            }
        }
    }

    /// The section being read is answered, for every question it belongs to.
    fn mark_answered(&mut self) {
        for id in self.section.drain(..) {
            self.ids.insert(id, State::Answered);
        }
    }
}

/// A Markdown heading's text: one to six hashes, a space or tab, and any
/// closing hashes left out.
fn heading(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    ((1..=6).contains(&level) && text.starts_with([' ', '\t']))
        .then(|| text.trim().trim_end_matches('#').trim())
}

/// A lowercase heading's words, each of which may name a question: runs of
/// ASCII letters, digits and hyphens.
fn words(title: &str) -> impl Iterator<Item = &str> {
    title
        .split(|character: char| {
            !(character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-')
        })
        .filter(|word| !word.is_empty())
}

/// The text after an `Answer:` label, with any list, quote or emphasis
/// markers around the label left out.
fn answer_text(line: &str) -> Option<&str> {
    let markers = ['-', '*', '>', '_', ' ', '\t'];
    let line = line.trim_start_matches(markers);
    let label = line.get(.."answer".len())?;
    if !label.eq_ignore_ascii_case("answer") {
        return None;
    }
    let rest = line["answer".len()..].trim_start_matches(['*', '_']);
    let rest = rest.strip_prefix(':')?;
    Some(rest.trim_start_matches(['*', '_']).trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: &str, text: &str) -> Question {
        Question {
            id: id.into(),
            question: text.into(),
            command: None,
        }
    }

    /// The `ids` answered in `open`, in the order asked.
    fn answers<'a>(open: &str, ids: &[&'a str]) -> Vec<&'a str> {
        let answered = answered(open, ids.iter().copied());
        ids.iter()
            .copied()
            .filter(|id| answered.contains(id))
            .collect()
    }

    #[test]
    fn an_answer_is_text_after_answer_under_the_questions_heading() {
        let open = "# Open threads\n\n## pause-crons\n\nPause them?\n\nAnswer:\n\n\
                    ## retire-droplet\n\nRetire it?\n\nAnswer: yes, on Friday.\n\n\
                    ### Question `keep-key`\n\n- **Answer:**\n  Keep it.\n\n\
                    ## other\n\nAnswer: not this one\n";
        let ids = [
            "pause-crons",
            "retire-droplet",
            "keep-key",
            "missing",
            "pause",
        ];
        assert_eq!(answers(open, &ids), ["retire-droplet", "keep-key"]);
        // A blank answer stops at the next heading, of any level.
        let blank = "## pause-crons\nAnswer:\n#### next\nText\n";
        assert_eq!(answers(blank, &["pause-crons"]), Vec::<&str>::new());
    }

    #[test]
    fn formatted_and_multiline_answers_count() {
        let open = "## a\n\n> **Answer**: yes\n\n\
                    ## b\n\n* _answer:_ no\n\n\
                    ## c\n\nANSWER:\n\n\n   Later, once the\n   key is rotated.\n\n\
                    ## d\n\nAnswer:\n\n\n\
                    ## e\n\nAnswers are below.\n\nNo label.\n\n\
                    ## f ##\n\nAnswer:*\n";
        let ids = ["a", "b", "c", "d", "e", "f"];
        assert_eq!(answers(open, &ids), ["a", "b", "c"]);
    }

    #[test]
    fn the_first_heading_that_names_a_question_holds_its_answer() {
        let later_answer = "## a\n\nAnswer:\n\n## a\n\nAnswer: yes\n";
        assert_eq!(answers(later_answer, &["a"]), Vec::<&str>::new());
        let earlier_answer = "## a\n\nAnswer: yes\n\n## a\n\nAnswer:\n";
        assert_eq!(answers(earlier_answer, &["a"]), ["a"]);
        // Another thread's text can't answer it.
        let other = "## a\n\nAnswer:\n\n## b\n\nAnswer: yes\n";
        assert_eq!(answers(other, &["a"]), Vec::<&str>::new());
    }

    #[test]
    fn a_heading_names_whole_ids_and_may_name_several() {
        let open = "## Pause-Crons and `keep-key`, with retire-droplet-2\n\nAnswer: all three\n";
        let ids = [
            "pause-crons",
            "keep-key",
            "retire-droplet-2",
            "pause",
            "retire-droplet",
        ];
        assert_eq!(
            answers(open, &ids),
            ["pause-crons", "keep-key", "retire-droplet-2"]
        );
        // One already given a section keeps it; the others share the new one.
        let shared = "## a\n\nAnswer:\n\n## a, b\n\nAnswer: yes\n";
        assert_eq!(answers(shared, &["a", "b"]), ["b"]);
        // Not a heading: no space after the hashes, or more than six.
        let not_headings = "##a\nAnswer: yes\n####### b\nAnswer: yes\n";
        assert_eq!(answers(not_headings, &["a", "b"]), Vec::<&str>::new());
    }

    #[test]
    fn an_existing_heading_keeps_its_place_with_or_without_indentation_or_an_answer() {
        let supplied = "# Open threads\n\n  ## pause-crons\n\nPause them?\n\nAnswer: yes\n\n\
                        \t### `retire-droplet` #\n\nAnswer:";
        let mut open = supplied.to_owned();
        add_missing(
            &mut open,
            &[
                question("keep-key", "Keep it?"),
                question("pause-crons", "Pause them?"),
                question("retire-droplet", "Retire it?"),
                question("rotate", "Rotate it?\nBefore March."),
            ],
        );
        assert_eq!(
            open,
            format!(
                "{supplied}\n## keep-key\n\nKeep it?\n\nAnswer:\n\
                 \n## rotate\n\nRotate it?\nBefore March.\n\nAnswer:\n"
            )
        );
        let ids = ["keep-key", "pause-crons", "retire-droplet", "rotate"];
        assert_eq!(answers(&open, &ids), ["pause-crons"]);
    }

    #[test]
    fn an_appended_question_can_carry_a_later_questions_heading() {
        let mut open = "# Open threads\n".to_owned();
        let questions = [
            question("a", "Two parts.\n\n## b\n\nThe second part."),
            question("b", "B?"),
            question("c", "C?"),
        ];
        add_missing(&mut open, &questions);
        assert_eq!(
            open,
            "# Open threads\n\n## a\n\nTwo parts.\n\n## b\n\nThe second part.\n\nAnswer:\n\
             \n## c\n\nC?\n\nAnswer:\n"
        );
        assert_eq!(answers(&open, &["a", "b", "c"]), Vec::<&str>::new());
        // A question asked twice gets one section.
        let mut twice = String::new();
        add_missing(&mut twice, &[question("a", "A?"), question("a", "A?")]);
        assert_eq!(twice, "\n## a\n\nA?\n\nAnswer:\n");
    }
}
