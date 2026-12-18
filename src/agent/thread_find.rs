//! Find within one conversation, including messages outside the visible list.

use std::ops::Range;
use std::path::Path;

use super::transcript::{Entry, ToolKind, TurnEnd};
use super::view::Documents;
use crate::diagrams;
use crate::find::{self, Found, MatchReveal, Matcher};
use crate::markdown;
use crate::selection::Place;

/// Selection and find both number a message's Markdown blocks from here.
pub(super) const ROWS_PER_ENTRY: usize = 10_000;

#[derive(Default)]
pub(super) struct ThreadFind {
    matcher: Option<Matcher>,
    matches: Vec<Range<Place>>,
    current: Option<usize>,
    reveal: MatchReveal,
    dirty_from: Option<usize>,
    answers: u64,
    editing: Option<usize>,
}

impl ThreadFind {
    pub fn set_query(&mut self, matcher: Option<Matcher>) {
        self.matcher = matcher;
        self.dirty_from = Some(0);
        self.current = None;
        self.reveal.cancel();
    }

    pub fn changed(&mut self, from: usize) {
        self.dirty_from = Some(self.dirty_from.map_or(from, |old| old.min(from)));
    }

    /// Only the changed suffix needs searching as a reply streams in.
    /// Keep the reader's place as new results arrive.
    pub fn sync(
        &mut self,
        entries: &[Entry],
        documents: &Documents,
        folder: Option<&Path>,
        editing: Option<usize>,
    ) -> bool {
        if self.answers != diagrams::answers() || self.editing != editing {
            self.answers = diagrams::answers();
            self.editing = editing;
            self.dirty_from = Some(0);
        }
        let Some(from) = self.dirty_from.take() else {
            return false;
        };
        let previous = self.current.map(|i| self.matches[i].start);
        let keep = self
            .matches
            .partition_point(|hit| hit.start.row < from * ROWS_PER_ENTRY);
        self.matches.truncate(keep);
        if let Some(matcher) = &self.matcher {
            for (index, entry) in entries.iter().enumerate().skip(from) {
                if self.matches.len() >= find::MAX_MATCHES {
                    break;
                }
                let row = index * ROWS_PER_ENTRY;
                let (source, streaming) = match entry {
                    Entry::User(_) if editing == Some(index) => continue,
                    Entry::User(text)
                    | Entry::Notice { text, .. }
                    | Entry::TurnEnd(TurnEnd {
                        error: Some(text), ..
                    }) => {
                        matcher.find_piece(row, 0, text, &mut self.matches);
                        continue;
                    }
                    Entry::Text(reply) => (&reply.text, reply.streaming),
                    Entry::Tool(tool)
                        if tool.kind == ToolKind::Plan && !tool.output.trim().is_empty() =>
                    {
                        (&tool.output, false)
                    }
                    _ => continue,
                };
                // Reuse the rendered reply. If it hasn't been drawn yet,
                // skip syntax highlighting and file lookups during find.
                let plain;
                let document = match documents.get(&index) {
                    Some((len, live, _, doc)) if *len == source.len() && *live == streaming => {
                        doc.as_ref()
                    }
                    _ => {
                        plain = markdown::parse(source, &|_, _| Vec::new());
                        &plain
                    }
                };
                document.find_into(matcher, folder, row, &mut self.matches);
            }
        }
        self.current = self.matches.len().checked_sub(1).map(|last| {
            previous.map_or(last, |place| {
                self.matches
                    .partition_point(|hit| hit.start < place)
                    .min(last)
            })
        });
        if previous.is_none() && self.current.is_some() {
            self.reveal.start();
        }
        true
    }

    pub fn step(&mut self, forward: bool) {
        self.current = find::step(self.current, self.matches.len(), forward);
        self.reveal.start();
    }

    pub fn found(&self) -> Found<'_> {
        Found {
            matches: &self.matches,
            current: self.current,
            scroll: self.reveal.scroll(),
        }
    }

    pub fn reveal_current(
        &mut self,
        list: &gpui::ListState,
        selection: &crate::selection::Selection,
        cx: &mut gpui::Context<super::AgentView>,
    ) {
        let target = self.current.map(|i| {
            let hit = &self.matches[i];
            (hit.start.row / ROWS_PER_ENTRY, hit)
        });
        self.reveal.take(list, selection, target, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::transcript::{Tool, Transcript, Update};

    fn search(query: &str) -> ThreadFind {
        let mut find = ThreadFind::default();
        find.set_query(Matcher::new(query, Default::default()).unwrap());
        find
    }

    #[test]
    fn searches_messages_as_drawn_and_steps_from_newest_to_oldest() {
        let mut chat = Transcript::default();
        chat.add_user("é\nCat cat", None);
        chat.apply(Update::Text {
            id: "reply".into(),
            text: "# Hello\n\n- **Cat**\n- [kitten](https://cat.test)\n\n```\n猫 cat\n```".into(),
        });
        let mut find = search("cat");
        find.sync(&chat.entries, &Documents::new(), None, None);
        let places: Vec<_> = find
            .matches
            .iter()
            .map(|hit| {
                (
                    hit.start.row,
                    hit.start.piece,
                    hit.start.offset,
                    hit.end.offset,
                )
            })
            .collect();
        assert_eq!(
            places,
            [
                (0, 0, 3, 6),
                (0, 0, 7, 10),
                (ROWS_PER_ENTRY + 1, 0, 0, 3),
                (ROWS_PER_ENTRY + 2, 0, 4, 7),
            ]
        );
        assert_eq!(find.current, Some(3));
        assert_eq!(find.found().highlights(0, 0, "é\nCat cat").len(), 2);
        find.step(false);
        assert_eq!(find.current, Some(2));
        find.step(true);
        find.step(true);
        assert_eq!(find.current, Some(0));
        find.step(false);
        assert_eq!(find.current, Some(3));
    }

    #[test]
    fn streaming_and_rewinding_refresh_results_without_losing_the_current_message() {
        let mut chat = Transcript::default();
        let mut find = search("word");
        let sync = |chat: &mut Transcript, find: &mut ThreadFind| {
            find.changed(chat.take_dirty().unwrap());
            find.sync(&chat.entries, &Documents::new(), None, None);
        };
        chat.add_user("word", None);
        chat.apply(Update::TextDelta {
            id: "1".into(),
            text: "wo".into(),
        });
        sync(&mut chat, &mut find);
        assert_eq!(find.matches.len(), 1);
        chat.apply(Update::TextDelta {
            id: "1".into(),
            text: "rd".into(),
        });
        sync(&mut chat, &mut find);
        assert_eq!((find.matches.len(), find.current), (2, Some(0)));
        find.step(true);
        chat.apply(Update::Text {
            id: "1".into(),
            text: "done".into(),
        });
        sync(&mut chat, &mut find);
        assert_eq!((find.matches.len(), find.current), (1, Some(0)));
        chat.cut(0);
        sync(&mut chat, &mut find);
        find.step(false);
        assert_eq!((find.matches.len(), find.current), (0, None));
    }

    #[test]
    fn match_limit_is_shared_across_messages() {
        let mut find = search("a");
        let entries = [
            Entry::User("a".repeat(find::MAX_MATCHES - 1)),
            Entry::User("a a\na a".into()),
            Entry::User("a".into()),
        ];
        find.sync(&entries, &Documents::new(), None, None);
        assert_eq!(find.matches.len(), find::MAX_MATCHES);
        let last = find.matches.last().unwrap();
        assert_eq!((last.start.row, last.start.offset), (ROWS_PER_ENTRY, 0));
    }

    #[test]
    fn skips_hidden_text_and_obeys_the_find_options() {
        let mut plan = Tool::new("1", ToolKind::Plan, "Plan");
        plan.output = "A **task**".into();
        let entries = [
            Entry::User("task".into()),
            Entry::Tool(plan),
            Entry::Notice {
                error: false,
                text: "Task tasks task".into(),
            },
            Entry::Tool(Tool::new("2", ToolKind::Command, "task")),
        ];
        let mut find = ThreadFind::default();
        let options = find::FindOptions {
            match_case: true,
            whole_word: true,
            regex: true,
        };
        find.set_query(Matcher::new("t.sk", options).unwrap());
        find.sync(&entries, &Documents::new(), None, Some(0));
        assert_eq!(find.matches.len(), 2);
        assert_eq!(find.matches[0].start.row, ROWS_PER_ENTRY);
        assert_eq!(find.matches[1].start.offset, 11);
        find.sync(&entries, &Documents::new(), None, None);
        assert_eq!((find.matches.len(), find.current), (3, Some(2)));
        find.set_query(None);
        find.sync(&entries, &Documents::new(), None, None);
        assert!(find.matches.is_empty());
        assert_eq!(find.current, None);
    }
}
