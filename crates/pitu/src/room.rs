//! Room for another connection to an application, when there is none left.
//!
//! An unused connection can belong to one core, and then no other core can close it. A
//! request that finds nothing to close on its own core asks here. While there is room,
//! nobody comes here, so a request on a connection that was kept pays nothing.

use std::collections::VecDeque;
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};
use tokio::task::yield_now;
use tokio::time::error::Elapsed;
use tokio::time::timeout;

use crate::limits;

/// The longest that a request waits for the other cores. One that is busy answers late.
pub const LONGEST_WAIT: Duration = Duration::from_millis(50);

/// How often a core closes a connection here, or tries to open one, before its other
/// requests have a turn.
const AT_ONCE: usize = 32;

/// Call `open`, after `make_room` if the server `is_full`. If the system has no file left
/// for it, make room and call it again. All of this together ends after the `limit`.
///
/// Another request can be faster to use that room, so this can take a few tries.
///
/// # Errors
///
/// Returns an error if the time is up.
pub async fn with_room<T, O, R>(
    limit: Duration,
    is_full: bool,
    mut open: impl FnMut() -> O,
    mut make_room: impl FnMut() -> R,
) -> Result<io::Result<T>, Elapsed>
where
    O: Future<Output = io::Result<T>>,
    R: Future<Output = bool>,
{
    let tries = async {
        if is_full {
            make_room().await;
        }
        let mut is_last = false;
        let mut tries = 0_usize;
        loop {
            let result = open().await;
            if is_last || !result.as_ref().is_err_and(limits::lacks_files) {
                return result;
            }
            // A core can close a connection for another reason, or answer too late. So
            // there is one more try after nobody made room.
            is_last = !make_room().await;
            // Without a pause, the time could not end while all of this fails at once.
            tries += 1;
            if tries % AT_ONCE == 0 {
                yield_now().await;
            }
        }
    };
    timeout(limit, tries).await
}

/// What a core has to do with unused connections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Core {
    /// It has none.
    #[default]
    Empty,
    /// It can have some, and a task that looks after them.
    Keeps,
    /// That task was told that a request needs room, and has not answered.
    Asked,
}

#[derive(Debug, Default)]
struct State {
    cores: Vec<Core>,
    /// The requests that need room. The first one came first.
    waiting: VecDeque<oneshot::Sender<()>>,
}

impl State {
    /// Forget those that do not wait any longer. All wait equally long, so they are in
    /// front, and only the requests of that time stay here.
    fn forget(&mut self) {
        while self.waiting.front().is_some_and(oneshot::Sender::is_closed) {
            self.waiting.pop_front();
        }
    }
}

/// Where the requests of all cores ask for room.
///
/// A core that was asked is not asked again until it has answered, and it answers all that
/// wait. So a thousand requests at once do not wake it a thousand times, and a core that is
/// busy keeps nobody from the others.
#[derive(Debug)]
pub struct Room {
    state: Mutex<State>,
    calls: Box<[Notify]>,
}

impl Room {
    /// For this number of cores.
    pub fn new(cores: usize) -> Self {
        let state = State {
            cores: vec![Core::default(); cores],
            ..State::default()
        };
        Self {
            state: Mutex::new(state),
            calls: (0..cores).map(|_| Notify::new()).collect(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ask the other cores to close an unused connection. Returns whether one did. It does
    /// not wait if none of them can have one.
    pub async fn ask(&self, own: usize) -> bool {
        let told = {
            let mut state = self.state();
            let mut can_help = false;
            for (core, now) in state.cores.iter_mut().enumerate() {
                if core == own || *now == Core::Empty {
                    continue;
                }
                can_help = true;
                if *now == Core::Keeps {
                    *now = Core::Asked;
                    self.calls[core].notify_one();
                }
            }
            if !can_help {
                return false;
            }
            state.forget();
            let (tell, told) = oneshot::channel();
            state.waiting.push_back(tell);
            told
        };
        matches!(timeout(LONGEST_WAIT, told).await, Ok(Ok(())))
    }

    /// This core has its first unused connection, and a task that calls [`Self::answer`] until
    /// that says no.
    pub fn keeps(&self, core: usize) {
        self.state().cores[core] = Core::Keeps;
    }

    /// Wait until somebody needs room.
    pub async fn called(&self, core: usize) {
        self.calls[core].notified().await;
    }

    /// Make room for those that wait, while this core `has_one` that it can `close`. No other
    /// core waits for that. Returns whether this core still has one. If not, nobody asks it
    /// again before it [keeps](Self::keeps) another.
    pub async fn answer(
        &self,
        core: usize,
        has_one: impl Fn() -> bool,
        mut close: impl FnMut(),
    ) -> bool {
        let mut closed = 0;
        // It looks before it claims a request. The others would miss one that it cannot help.
        while has_one() {
            let Some(tell) = self.next(core) else {
                return true;
            };
            close();
            let _ = tell.send(());
            closed += 1;
            // If nothing is left, whoever still waits hears that first.
            if closed % AT_ONCE == 0 && has_one() {
                yield_now().await;
            }
        }
        self.leaves(core);
        false
    }

    /// The first request that waits. If there is none, this core has answered.
    fn next(&self, core: usize) -> Option<oneshot::Sender<()>> {
        let mut state = self.state();
        state.forget();
        let next = state.waiting.pop_front();
        if next.is_none() {
            state.cores[core] = Core::Keeps;
        }
        next
    }

    /// This core has no unused connection any more.
    pub fn leaves(&self, core: usize) {
        self.done(core, Core::Empty);
    }

    /// This core cannot help those that wait.
    fn done(&self, core: usize, now: Core) {
        let mut state = self.state();
        state.cores[core] = now;
        if !state.cores.contains(&Core::Asked) {
            // Nobody has anything, so nobody waits for nothing.
            state.waiting.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use tokio::time::{Instant, sleep};

    use super::*;

    fn poll<T>(future: std::pin::Pin<&mut impl Future<Output = T>>) -> Poll<T> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Whether this core was called since the last look.
    fn is_called(room: &Room, core: usize) -> bool {
        poll(pin!(room.called(core))).is_ready()
    }

    /// The core has as many unused connections as `left`, and answers.
    fn answers(room: &Room, core: usize, left: usize) -> bool {
        let left = Cell::new(left);
        let close = || left.set(left.get() - 1);
        poll(pin!(room.answer(core, || left.get() > 0, close))).is_ready()
    }

    fn lacks_a_file<T>() -> io::Result<T> {
        Err(io::Error::from_raw_os_error(24))
    }

    /// There is room each time, and others are always faster.
    #[tokio::test(start_paused = true)]
    async fn all_tries_together_end_after_the_limit() {
        let limit = Duration::from_secs(5);
        for (is_full, dial, room) in [
            (false, 100, 0),
            (true, 700, 40),
            (true, 0, 1),
            (false, 60_000, 0),
        ] {
            let start = Instant::now();
            let open = || async {
                sleep(Duration::from_millis(dial)).await;
                lacks_a_file::<()>()
            };
            let make_room = || async {
                sleep(Duration::from_millis(room)).await;
                true
            };
            let result = timeout(limit * 100, with_room(limit, is_full, open, make_room)).await;
            assert!(result.expect("no end").is_err(), "{dial} {room}");
            assert_eq!(start.elapsed(), limit, "{dial} {room}");
        }
    }

    /// The time ends although nothing here ever waits.
    #[tokio::test]
    async fn tries_that_fail_at_once_end_too() {
        let mut tries = 0;
        let open = || {
            tries += 1;
            assert!(tries < 20_000_000, "no end");
            async { lacks_a_file::<()>() }
        };
        let result = with_room(LONGEST_WAIT, false, open, || async { true }).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn only_a_missing_file_is_a_reason_to_try_again() {
        for (is_full, errors, has_room, expected, calls, rooms) in [
            (false, &[][..], true, None, 1, 0),
            (true, &[], true, None, 1, 1),
            (true, &[], false, None, 1, 1),
            (false, &[24, 23], true, None, 3, 2),
            // Somebody else made room, and once is enough to find out.
            (false, &[24], false, None, 2, 1),
            (false, &[24, 24, 24], false, Some(24), 2, 1),
            // Connection refused, by the number of Linux.
            (false, &[111, 24], true, Some(111), 1, 0),
            (false, &[24, 111], true, Some(111), 2, 1),
        ] {
            let (mut called, mut made) = (0, 0);
            let open = || {
                let error = errors.get(called).copied();
                called += 1;
                async move { error.map_or(Ok(()), |code| Err(io::Error::from_raw_os_error(code))) }
            };
            let make_room = || {
                made += 1;
                async move { has_room }
            };
            let result = with_room(LONGEST_WAIT, is_full, open, make_room).await;
            let code = result.unwrap().err().and_then(|error| error.raw_os_error());
            assert_eq!((code, called, made), (expected, calls, rooms), "{errors:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_waits_when_no_other_core_has_anything() {
        let start = Instant::now();
        let room = Room::new(3);
        assert!(!room.ask(0).await);
        // Its own connections are gone already when a core asks.
        room.keeps(0);
        assert!(!room.ask(0).await);
        room.keeps(1);
        room.leaves(1);
        assert!(!room.ask(0).await);
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(room.state().waiting.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn many_requests_call_each_core_once() {
        let room = Room::new(3);
        room.keeps(1);
        room.keeps(2);
        let mut asking: Vec<_> = (0..1000).map(|_| Box::pin(room.ask(0))).collect();
        for request in &mut asking {
            assert!(poll(request.as_mut()).is_pending());
        }
        assert_eq!(
            [0, 1, 2].map(|core| is_called(&room, core)),
            [false, true, true]
        );
        assert_eq!([0, 1, 2].map(|core| is_called(&room, core)), [false; 3]);
        // The first core has 10, and the second one has 5.
        assert!(answers(&room, 1, 10));
        assert!(answers(&room, 2, 5));
        let start = Instant::now();
        for (index, request) in asking.into_iter().enumerate() {
            assert_eq!(request.await, index < 15, "{index}");
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_core_keeps_nobody_from_the_others() {
        let room = Room::new(3);
        room.keeps(1);
        room.keeps(2);
        for round in 0..3 {
            let mut asking = pin!(room.ask(0));
            assert!(poll(asking.as_mut()).is_pending());
            // The second one is called once, and never answers.
            assert_eq!(is_called(&room, 2), round == 0);
            assert!(is_called(&room, 1), "{round}");
            assert!(answers(&room, 1, 1));
            assert_eq!(poll(asking), Poll::Ready(true), "{round}");
            room.keeps(1);
        }
    }

    /// Another core can ask before the task of this one has ended.
    #[tokio::test(start_paused = true)]
    async fn a_core_that_closed_its_last_one_is_not_asked_again() {
        let room = Room::new(2);
        for left in [0, 1] {
            room.keeps(1);
            let mut asking = pin!(room.ask(0));
            assert!(poll(asking.as_mut()).is_pending());
            assert!(is_called(&room, 1));
            assert!(answers(&room, 1, left));
            assert_eq!(poll(asking), Poll::Ready(left == 1));
            assert_eq!(poll(pin!(room.ask(0))), Poll::Ready(false), "{left}");
            assert!(!is_called(&room, 1));
        }
    }

    /// Its own requests have a turn while it closes many. They can take the one that is left,
    /// or keep another.
    #[tokio::test(start_paused = true)]
    async fn a_core_looks_again_after_the_turn_of_its_own_requests() {
        for later in [0, 2] {
            let room = Room::new(2);
            room.keeps(1);
            let mut asking: Vec<_> = (0..AT_ONCE).map(|_| Box::pin(room.ask(0))).collect();
            for request in &mut asking {
                assert!(poll(request.as_mut()).is_pending());
            }
            assert!(is_called(&room, 1));
            let left = Cell::new(AT_ONCE + 1);
            let close = || left.set(left.get() - 1);
            let mut answer = pin!(room.answer(1, || left.get() > 0, close));
            assert!(poll(answer.as_mut()).is_pending());
            assert_eq!(left.get(), 1);
            left.set(later);
            assert_eq!(poll(answer), Poll::Ready(later > 0));
            assert_eq!(left.get(), later);
            // It is asked again only if it has one.
            let is_asked = poll(pin!(room.ask(0))).is_pending();
            assert_eq!((is_asked, is_called(&room, 1)), (later > 0, later > 0));
        }
    }

    /// Those that it cannot help do not wait for the turn of its own requests.
    #[tokio::test(start_paused = true)]
    async fn a_core_that_closed_all_says_so_at_once() {
        for has in [1, AT_ONCE - 1, AT_ONCE, AT_ONCE + 1, 2 * AT_ONCE] {
            let room = Room::new(2);
            room.keeps(1);
            let mut asking: Vec<_> = (0..=has).map(|_| Box::pin(room.ask(0))).collect();
            for request in &mut asking {
                assert!(poll(request.as_mut()).is_pending());
            }
            let left = Cell::new(has);
            let close = || left.set(left.get() - 1);
            let mut answer = pin!(room.answer(1, || left.get() > 0, close));
            let mut turns = 0;
            while poll(answer.as_mut()).is_pending() {
                assert!(left.get() > 0, "{has}");
                turns += 1;
            }
            assert_eq!(turns, (has - 1) / AT_ONCE);
            let start = Instant::now();
            let mut helped = 0;
            for request in asking {
                helped += usize::from(request.await);
            }
            assert_eq!((helped, start.elapsed()), (has, Duration::ZERO));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_core_that_has_none_takes_no_request_from_the_others() {
        let room = Room::new(3);
        room.keeps(1);
        room.keeps(2);
        let mut asking = pin!(room.ask(0));
        assert!(poll(asking.as_mut()).is_pending());
        let others_answer = || {
            assert!(answers(&room, 2, 1));
            false
        };
        room.answer(1, others_answer, || unreachable!()).await;
        assert_eq!(poll(asking), Poll::Ready(true));
    }

    #[tokio::test(start_paused = true)]
    async fn a_core_that_closes_many_stops_no_other_core() {
        const MANY: usize = 3 * AT_ONCE;
        let room = Room::new(3);
        room.keeps(1);
        let mut asking: Vec<_> = (0..MANY).map(|_| Box::pin(room.ask(0))).collect();
        for request in &mut asking {
            assert!(poll(request.as_mut()).is_pending());
        }
        let closed = Cell::new(0);
        let close = || {
            assert!(room.state.try_lock().is_ok(), "others wait for this");
            closed.set(closed.get() + 1);
        };
        let mut answer = pin!(room.answer(1, || true, close));
        // Its own requests have a turn in between.
        for turn in 1..=3 {
            assert!(poll(answer.as_mut()).is_pending());
            assert_eq!(closed.get(), turn * AT_ONCE);
        }
        assert!(poll(answer).is_ready());
        for request in asking {
            assert!(request.await);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_core_that_does_not_answer_holds_nobody_for_long() {
        let room = Room::new(3);
        room.keeps(1);
        let start = Instant::now();
        assert!(!room.ask(0).await);
        assert_eq!(start.elapsed(), LONGEST_WAIT);
        // Those that are gone leave nothing behind, however long it takes.
        for _ in 0..100 {
            assert!(!room.ask(0).await);
            assert_eq!(room.state().waiting.len(), 1);
        }
        // Nothing is closed for them.
        room.answer(1, || true, || unreachable!()).await;
        // It ends while it is asked, and that is an answer too.
        let mut asking = pin!(room.ask(0));
        assert!(poll(asking.as_mut()).is_pending());
        room.leaves(1);
        assert_eq!(poll(asking), Poll::Ready(false));
    }
}
