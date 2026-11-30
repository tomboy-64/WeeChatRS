//! Scrollback of a WeeChat buffer: how much of it is loaded, loading more of it,
//! and the strip above the chat that shows and controls that.
//!
//! WeeChat's relay API takes only a count: `lines=-N` returns the newest N lines. There
//! is no offset, no date filter and no total, so loading more means asking for a larger N
//! and merging the answer into what is already held. That a request was not filled (fewer
//! lines came back than were asked for) is the only sign that WeeChat has nothing older.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

use egui::{Color32, RichText};

use crate::relay::models::Line;
use crate::ui::app::{WeeChatApp, MAX_STORED_LINES};

/// What is known about the history of one buffer.
#[derive(Default)]
pub(crate) struct HistoryState {
    /// Lines asked for by the requests still unanswered, oldest first. WeeChat answers
    /// in the order it was asked. A reply with no request behind it (the fset panel's)
    /// finds this empty, and then nothing can be said about the end.
    pub(crate) pending: VecDeque<usize>,
    /// WeeChat has no lines older than the oldest one held.
    pub(crate) exhausted: bool,
}

/// How many lines a buffer holds at most. Read from event handling, which can't borrow
/// the app's settings while it holds a buffer, so it lives here and the app keeps it
/// in sync with the setting.
static MAX_LINES: AtomicUsize = AtomicUsize::new(MAX_STORED_LINES);

pub(crate) fn max_lines() -> usize {
    MAX_LINES.load(Ordering::Relaxed)
}

pub(crate) fn set_max_lines(n: usize) {
    MAX_LINES.store(n.max(100), Ordering::Relaxed);
}

/// Steps offered by the strip, as lines more than are loaded now.
const STEPS: [usize; 3] = [300, 1000, 5000];

fn num(id: &str) -> Option<i64> {
    id.parse().ok()
}

fn trimmed(mut lines: VecDeque<Line>, cap: usize) -> VecDeque<Line> {
    if lines.len() > cap {
        let excess = lines.len() - cap;
        lines.drain(0..excess);
    }
    lines
}

/// Merge `fetched`, the newest lines of a buffer as WeeChat has them now, into the lines
/// already held: older lines that join up with it stay, lines that arrived while the
/// request was out stay, and the rest is replaced by the fetched copy. Returns the new
/// list and whether older lines than the fetched ones were kept.
///
/// Line ids count up within a buffer. If they aren't all numbers, or don't ascend, the
/// fetched lines replace everything.
pub(crate) fn merge_lines(mut existing: VecDeque<Line>, fetched: Vec<Line>, cap: usize) -> (VecDeque<Line>, bool) {
    let replace = |fetched: Vec<Line>| (trimmed(fetched.into(), cap), false);
    let (Some(first), Some(last)) = (
        fetched.first().and_then(|l| num(&l.id)),
        fetched.last().and_then(|l| num(&l.id)),
    ) else {
        return replace(fetched);
    };
    let ids: Option<Vec<i64>> = existing.iter().map(|l| num(&l.id)).collect();
    let Some(ids) = ids.filter(|ids| ids.windows(2).all(|w| w[0] < w[1])) else {
        return replace(fetched);
    };
    if first > last {
        return replace(fetched);
    }
    let older_end = ids.partition_point(|&id| id < first);
    let newer_start = ids.partition_point(|&id| id <= last);
    // Older lines are kept only when they reach the fetched ones; a gap between them
    // would show as a jump in time.
    let touches = ids.last().is_some_and(|&id| id >= first);
    let newer = existing.split_off(newer_start);
    existing.truncate(older_end);
    let kept_older = touches && older_end > 0;
    let mut out = if touches { existing } else { VecDeque::new() };
    out.extend(fetched);
    out.extend(newer);
    (trimmed(out, cap), kept_older)
}

/// Whether WeeChat has no lines older than the oldest held, after a reply of `received`
/// lines to a request for `requested`.
pub(crate) fn is_exhausted(received: usize, requested: usize, was_exhausted: bool, kept_older: bool) -> bool {
    if requested == 0 {
        return was_exhausted;
    }
    received < requested || (kept_older && was_exhausted)
}

fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl WeeChatApp {
    /// Ask WeeChat for the newest `total` lines of a buffer (more than are held, to
    /// load older ones). The answer is merged in, and the oldest line in view stays
    /// where it is.
    pub(crate) fn request_history(&mut self, buf_id: &str, total: usize) {
        let total = total.min(self.max_stored_lines);
        let anchor = self.chat_view_start.clone().or_else(|| {
            self.buffer_by_id(buf_id).and_then(|b| b.messages.front()).map(|l| l.id.clone())
        });
        // Show all of what arrives.
        self.chat_view_start = None;
        self.history_expanded.insert(buf_id.to_string());
        self.loading_more_buffer_id = Some(buf_id.to_string());
        self.history_anchor = anchor.map(|id| (buf_id.to_string(), id));
        self.history.entry(buf_id.to_string()).or_default().pending.push_back(total);
        if let Some((client, raw_id)) = self.client_for_buffer(buf_id) {
            client.fetch_lines(&raw_id, total);
        }
    }

    /// The strip above a WeeChat buffer's chat: how many lines are loaded and from when,
    /// and buttons to load more. Returns the total to request when one was chosen.
    pub(crate) fn draw_history_header(&mut self, ui: &mut egui::Ui, buf_id: &str, muted: Color32) -> Option<usize> {
        let (loaded, oldest) = {
            let b = self.buffer_by_id(buf_id)?;
            (b.messages.len(), b.messages.front().map(|l| l.timestamp))
        };
        let exhausted = self.history.get(buf_id).is_some_and(|h| h.exhausted);
        let loading = self.loading_more_buffer_id.as_deref() == Some(buf_id);
        let cap = self.max_stored_lines;
        let mut want = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let mut text = format!("{} lines loaded", grouped(loaded));
            if let Some(ts) = oldest {
                text.push_str(&format!(" · since {}", ts.with_timezone(&chrono::Local).format("%d %b %Y %H:%M")));
            }
            ui.label(RichText::new(text).small().color(muted));
            if loading {
                ui.spinner();
                return;
            }
            if exhausted {
                ui.label(RichText::new("· start of WeeChat's history").small().color(muted))
                    .on_hover_text(
                        "WeeChat has no older lines for this buffer in memory. It keeps at most \
                         weechat.history.max_buffer_lines_number lines per buffer (and \
                         weechat.history.max_buffer_lines_minutes of them); older ones exist \
                         only in its log files, which the relay can't read.",
                    );
                return;
            }
            if loaded >= cap {
                ui.label(RichText::new("· limit reached").small().color(muted))
                    .on_hover_text("Raise \"Lines kept per buffer\" in Settings to hold more.");
                return;
            }
            for step in STEPS {
                if ui.small_button(format!("+{}", grouped(step))).clicked() {
                    want = Some(loaded + step);
                }
            }
            if ui.small_button("All").on_hover_text("As many as WeeChat has, up to the limit in Settings").clicked() {
                want = Some(cap);
            }
            ui.add(egui::DragValue::new(&mut self.history_custom).range(100..=cap.max(100)).speed(50));
            let can = self.history_custom > loaded;
            if ui.add_enabled(can, egui::Button::new(RichText::new("Load").small()))
                .on_hover_text("Hold this many lines in total")
                .clicked()
            {
                want = Some(self.history_custom);
            }
        });
        want
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn line(id: &str) -> Line {
        Line::new(id.to_string(), Utc::now(), String::new(), format!("m{id}"), true, false)
    }

    fn lines(ids: std::ops::RangeInclusive<i64>) -> Vec<Line> {
        ids.map(|i| line(&i.to_string())).collect()
    }

    fn ids(d: &VecDeque<Line>) -> Vec<String> {
        d.iter().map(|l| l.id.clone()).collect()
    }

    fn range(a: i64, b: i64) -> Vec<String> {
        (a..=b).map(|i| i.to_string()).collect()
    }

    #[test]
    fn older_lines_and_late_arrivals_are_kept() {
        let existing: VecDeque<Line> = lines(1..=10).into();
        let (out, kept) = merge_lines(existing, lines(6..=8), 1000);
        assert_eq!(ids(&out), range(1, 10));
        assert!(kept);
    }

    #[test]
    fn a_bigger_fetch_takes_over() {
        let existing: VecDeque<Line> = lines(8..=10).into();
        let (out, kept) = merge_lines(existing, lines(1..=10), 1000);
        assert_eq!(ids(&out), range(1, 10));
        assert!(!kept);
    }

    #[test]
    fn a_gap_is_not_bridged() {
        let existing: VecDeque<Line> = lines(1..=5).into();
        let (out, kept) = merge_lines(existing, lines(20..=25), 1000);
        assert_eq!(ids(&out), range(20, 25));
        assert!(!kept);
    }

    #[test]
    fn fetched_copy_wins_over_held_lines() {
        let mut existing: VecDeque<Line> = lines(1..=5).into();
        existing[3].message = "old".into();
        let mut fetched = lines(3..=5);
        fetched[1].message = "new".into();
        let (out, _) = merge_lines(existing, fetched, 1000);
        assert_eq!(out[3].message, "new");
    }

    #[test]
    fn odd_ids_replace() {
        let existing: VecDeque<Line> = vec![line("a"), line("b")].into();
        let (out, kept) = merge_lines(existing, lines(1..=3), 1000);
        assert_eq!(ids(&out), range(1, 3));
        assert!(!kept);
    }

    #[test]
    fn an_empty_answer_empties_the_buffer() {
        let existing: VecDeque<Line> = lines(1..=3).into();
        let (out, kept) = merge_lines(existing, Vec::new(), 1000);
        assert!(out.is_empty());
        assert!(!kept);
    }

    #[test]
    fn the_cap_drops_the_oldest() {
        let existing: VecDeque<Line> = lines(1..=10).into();
        let (out, _) = merge_lines(existing, lines(8..=12), 6);
        assert_eq!(ids(&out), range(7, 12));
    }

    #[test]
    fn the_end_is_known_from_a_short_answer() {
        assert!(is_exhausted(40, 300, false, false));
        assert!(!is_exhausted(300, 300, false, false));
        // A refetch of the newest lines doesn't forget that the start was reached.
        assert!(is_exhausted(300, 300, true, true));
        assert!(!is_exhausted(300, 300, true, false));
        // Without a request of ours nothing changes.
        assert!(is_exhausted(5, 0, true, false));
        assert!(!is_exhausted(5, 0, false, false));
    }

    #[test]
    fn thousands_are_grouped() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(1234567), "1,234,567");
    }
}
