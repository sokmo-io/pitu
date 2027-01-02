//! Which answer goes first. See RFC 9218.

/// What a visitor says about one answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Priority {
    /// From 0, which is the most urgent, to 7.
    pub(super) urgency: u8,
    /// A part of the answer is of use before the rest is there.
    pub(super) is_incremental: bool,
}

impl Default for Priority {
    fn default() -> Self {
        Self {
            urgency: 3,
            is_incremental: false,
        }
    }
}

impl Priority {
    /// Read the value of a `priority` header or a `PRIORITY_UPDATE` frame. Whatever
    /// cannot be read counts as not sent.
    ///
    /// This recognises the two keys without checking the whole dictionary. Only the
    /// order in which this visitor gets its own answers depends on it.
    pub(super) fn read(value: &[u8]) -> Self {
        let mut priority = Self::default();
        for member in members(value) {
            let member = member.split(|&byte| byte == b';').next();
            match member.unwrap_or_default().trim_ascii() {
                [b'u', b'=', urgency @ b'0'..=b'7'] => priority.urgency = urgency - b'0',
                b"i" | b"i=?1" => priority.is_incremental = true,
                b"i=?0" => priority.is_incremental = false,
                _ => {}
            }
        }
        priority
    }
}

/// A comma in a quoted string belongs to the value, even for an unknown key.
fn members(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    enum Place {
        Outside,
        Quoted,
        Escaped,
    }
    let mut place = Place::Outside;
    value.split(move |&byte| {
        match (&place, byte) {
            (Place::Outside, b',') => return true,
            (Place::Outside, b'"') | (Place::Escaped, _) => place = Place::Quoted,
            (Place::Quoted, b'\\') => place = Place::Escaped,
            (Place::Quoted, b'"') => place = Place::Outside,
            _ => {}
        }
        false
    })
}

/// An answer that could send something now.
#[derive(Debug, Clone, Copy)]
pub(super) struct Candidate {
    pub(super) index: usize,
    pub(super) priority: Priority,
    /// The number of the last turn that it had, or of the last one before it came.
    pub(super) served: u64,
}

/// Every so many turns, the one that waited longest goes first. So nothing starves.
const FAIR: u64 = 8;

/// Whether the next turn goes to the answer that waited longest, after `turns` of them. `shut` of
/// those, where only the last three bits matter, began while the connection had no window. Only
/// heads could have them, so they do not use up the fair turn of a body that waits for the window.
pub(super) fn is_fair(turns: u64, shut: u8, has_window: bool) -> bool {
    let shut = u64::from(shut);
    let had = if has_window {
        turns.wrapping_sub(shut)
    } else {
        shut
    };
    had % FAIR == FAIR - 1
}

/// Which one has the next turn. One that `is_fair` goes to the one that waited longest.
///
/// The lowest urgency goes first. Within it, answers that are of no use in parts go one
/// after the other, and then the others take turns. All of them take turns while the
/// visitor `has_priorities` for none, because then nobody knows what helps it.
pub(super) fn choose(
    candidates: impl Iterator<Item = Candidate>,
    is_fair: bool,
    has_priorities: bool,
) -> Option<usize> {
    // Streams come in order of their IDs. On a tie keep the first.
    let first = if is_fair || !has_priorities {
        candidates.min_by_key(|candidate| candidate.served)
    } else {
        let key = |candidate: Candidate| {
            let Priority {
                urgency,
                is_incremental,
            } = candidate.priority;
            let turn = if is_incremental { candidate.served } else { 0 };
            (urgency, is_incremental, turn)
        };
        candidates.reduce(|best, next| if key(next) < key(best) { next } else { best })
    };
    first.map(|candidate| candidate.index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        for (value, urgency, is_incremental) in [
            ("", 3, false),
            ("u=0", 0, false),
            ("u=7, i", 7, true),
            ("i,u=1", 1, true),
            (" u=5 ,\ti=?1 ", 5, true),
            ("i, i=?0", 3, false),
            ("u=1, u=2", 2, false),
            ("u=1;a=b, i;c", 1, true),
            ("x=\"y\", u=4", 4, false),
            ("u=8, i", 3, true),
            ("u=2, i=1", 2, false),
            ("u=?1, i=\"true\"", 3, false),
            // Only the last recognised value wins, even if the last key has another type.
            ("u=0, u=8", 0, false),
            ("i, i=1", 3, true),
            // Nothing of this is a priority.
            ("u=8", 3, false),
            ("u=-1", 3, false),
            ("u=1.0", 3, false),
            ("u=10", 3, false),
            ("U=1, I", 3, false),
            ("u = 1", 3, false),
            ("i=1", 3, false),
            (",,,\0\u{ff}", 3, false),
        ] {
            let expected = Priority {
                urgency,
                is_incremental,
            };
            assert_eq!(Priority::read(value.as_bytes()), expected, "{value:?}");
        }
    }

    #[test]
    fn quoted_text_cannot_change_a_priority() {
        for text in [",u=0,i,", r#"a\",u=0,i,b"#, r"\\,u=0,i,", ";,i,"] {
            for member in [
                format!("x=\"{text}\""),
                format!("x;a=\"{text}\""),
                format!("u=\"{text}\""),
            ] {
                assert_eq!(
                    Priority::read(member.as_bytes()),
                    Priority::default(),
                    "{member}"
                );
                let value = format!("{member}, u=5");
                assert_eq!(
                    Priority::read(value.as_bytes()),
                    Priority::read(b"u=5"),
                    "{value}"
                );
            }
        }
    }

    /// Streams with their priority and the frames that they have. Returns who sends.
    fn order(streams: &[(u32, &str, usize)]) -> Vec<u32> {
        let has_priorities = streams.iter().any(|(_, value, _)| !value.is_empty());
        let mut answers: Vec<_> = streams
            .iter()
            .enumerate()
            .map(|(index, &(_, value, frames))| {
                let priority = Priority::read(value.as_bytes());
                let candidate = Candidate {
                    index,
                    priority,
                    served: 0,
                };
                (candidate, frames)
            })
            .collect();
        let mut order = Vec::new();
        for number in 1.. {
            let ready = answers.iter().filter(|(_, frames)| *frames > 0);
            let Some(next) = choose(
                ready.map(|(one, _)| *one),
                number % FAIR == 0,
                has_priorities,
            ) else {
                break;
            };
            order.push(streams[next].0);
            let (candidate, frames) = &mut answers[next];
            candidate.served = number;
            *frames -= 1;
        }
        order
    }

    #[test]
    fn the_order_of_frames() {
        // Without a word about priorities, in turns.
        assert_eq!(order(&[(1, "", 2), (3, "", 3)]), [1, 3, 1, 3, 3]);
        // One after the other, in the order of the requests.
        assert_eq!(order(&[(1, "u=3", 2), (3, "", 2)]), [1, 1, 3, 3]);
        // In turns.
        assert_eq!(order(&[(1, "i", 2), (3, "i", 3)]), [1, 3, 1, 3, 3]);
        // By urgency, also when the other came first.
        assert_eq!(order(&[(1, "u=5", 2), (3, "u=1", 2)]), [3, 3, 1, 1]);
        // What is of use only as a whole goes before what is not.
        assert_eq!(order(&[(1, "i", 1), (3, "", 2)]), [3, 3, 1]);
    }

    #[test]
    fn nothing_starves() {
        let order = order(&[(1, "u=0", 100), (3, "u=7", 5), (5, "u=7, i", 5)]);
        let turns: Vec<_> = (0..order.len()).filter(|&at| order[at] != 1).collect();
        assert_eq!(turns[..4], [7, 15, 23, 31]);
        assert_eq!(turns.len(), 10);
    }
}
