//! Which stream has news, when a request or its application wakes the connection.
//!
//! All requests of a connection run in its task. With one waker for all of them, each
//! call would mean a look at up to 100 requests.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Wake, Waker};

/// Who calls: the request of a stream, or whoever reads its upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum From {
    Answer = 0,
    Upload = 1,
}

const WORDS: usize = 4;

/// The number of streams that this has room for.
pub(super) const SLOTS: usize = WORDS * 64 / 2;

/// One bit for each slot and caller.
#[derive(Debug, Default)]
pub(super) struct News {
    bits: [AtomicU64; WORDS],
    /// The task looks at the bits before it ends its turn, so nobody has to wake it.
    is_busy: AtomicBool,
    task: Mutex<Option<Waker>>,
}

/// The calls until now.
#[derive(Debug, Clone, Copy)]
pub(super) struct Calls([u64; WORDS]);

impl Calls {
    pub(super) fn has(&self, slot: usize, from: From) -> bool {
        let bit = 2 * slot + from as usize;
        self.0[bit / 64] >> (bit % 64) & 1 == 1
    }
}

impl News {
    /// The task begins a turn.
    pub(super) fn begin(&self, task: &Waker) {
        self.is_busy.store(true, Ordering::SeqCst);
        let mut known = self.task.lock().unwrap_or_else(PoisonError::into_inner);
        if !known.as_ref().is_some_and(|known| known.will_wake(task)) {
            *known = Some(task.clone());
        }
    }

    /// Take the calls that nobody looked at yet.
    pub(super) fn take(&self) -> Calls {
        let take = |word: &AtomicU64| match word.load(Ordering::SeqCst) {
            0 => 0,
            _ => word.swap(0, Ordering::SeqCst),
        };
        Calls(std::array::from_fn(|index| take(&self.bits[index])))
    }

    pub(super) fn is_there(&self) -> bool {
        self.bits
            .iter()
            .any(|word| word.load(Ordering::SeqCst) != 0)
    }

    /// The task ends its turn. Returns whether somebody called too late for it.
    pub(super) fn end(&self) -> bool {
        self.is_busy.store(false, Ordering::SeqCst);
        self.is_there()
    }

    /// A waker for one slot.
    pub(super) fn waker(self: &Arc<Self>, slot: usize, from: From) -> Waker {
        let bit = 2 * slot + from as usize;
        Waker::from(Arc::new(Caller {
            news: Arc::clone(self),
            word: bit / 64,
            bit: 1 << (bit % 64),
        }))
    }
}

#[derive(Debug)]
struct Caller {
    news: Arc<News>,
    word: usize,
    bit: u64,
}

impl Wake for Caller {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let news = &self.news;
        news.bits[self.word].fetch_or(self.bit, Ordering::SeqCst);
        if !news.is_busy.load(Ordering::SeqCst) {
            let task = news.task.lock().unwrap_or_else(PoisonError::into_inner);
            let task = task.clone();
            if let Some(task) = task {
                task.wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[derive(Default)]
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_call_names_its_slot_and_wakes_the_task() {
        let (news, count) = (Arc::new(News::default()), Arc::new(Count::default()));
        let woken = || count.0.load(Ordering::SeqCst);
        news.begin(&Waker::from(Arc::clone(&count)));
        assert!(!news.end());
        for slot in [0, 31, 32, 99, SLOTS - 1] {
            for from in [From::Answer, From::Upload] {
                let before = woken();
                news.waker(slot, from).wake();
                assert_eq!(woken(), before + 1);
                let calls = news.take();
                for other in 0..SLOTS {
                    for source in [From::Answer, From::Upload] {
                        let expected = (other, source) == (slot, from);
                        assert_eq!(calls.has(other, source), expected);
                    }
                }
                assert!(!news.is_there());
            }
        }
    }

    #[test]
    fn a_call_during_a_turn_is_seen_at_its_end() {
        let (news, count) = (Arc::new(News::default()), Arc::new(Count::default()));
        let waker = news.waker(5, From::Answer);
        news.begin(&Waker::from(Arc::clone(&count)));
        waker.wake_by_ref();
        assert!(news.end() && news.take().has(5, From::Answer));
        assert_eq!(count.0.load(Ordering::SeqCst), 0);
    }

    /// Another thread calls while turns begin and end. Every call is either seen in a
    /// turn or wakes the task.
    #[test]
    fn no_call_is_lost() {
        let news = Arc::new(News::default());
        let waker = news.waker(1, From::Upload);
        let (called, calls) = std::sync::mpsc::channel();
        let (answered, answers) = std::sync::mpsc::channel();
        let calling = std::thread::spawn(move || {
            for _ in 0..20_000 {
                waker.wake_by_ref();
                called.send(()).unwrap();
                answers.recv().unwrap();
            }
        });
        for _ in 0..20_000 {
            let count = Arc::new(Count::default());
            news.begin(&Waker::from(Arc::clone(&count)));
            let mut is_seen = news.take().has(1, From::Upload);
            if news.end() {
                is_seen |= news.take().has(1, From::Upload);
            }
            calls.recv().unwrap();
            // It came in the turn, or it woke the task and left its mark.
            let is_woken = count.0.load(Ordering::SeqCst) > 0;
            assert!(is_seen || (is_woken && news.is_there()));
            let _ = news.take();
            answered.send(()).unwrap();
        }
        calling.join().unwrap();
    }
}
