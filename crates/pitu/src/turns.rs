//! Whose turn it is at the processes of one PHP-FPM. [RFC 0009] has the reasons.
//!
//! Only as many requests as there are processes have a [`Turn`]. The others wait here, each
//! visitor in a line of its own, and the lines take turns. While a place is free, only somebody
//! waits whose dropped requests still hold too many.
//!
//! [RFC 0009]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0009-php-fpm.md#the-queue

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::timeout;

/// So many requests wait for each process. The time in a full queue is this many times that of
/// a page, however many processes there are.
pub const FOR_EACH: usize = 64;
/// How long a request waits for its turn.
pub const LONGEST_WAIT: Duration = Duration::from_secs(10);

/// One request that waits.
#[derive(Debug)]
struct Waiter {
    /// Later ones have a higher number.
    id: u64,
    /// Dropping this says that there is no place for it any more.
    tell: oneshot::Sender<()>,
}

/// The requests of one visitor. It is never empty.
#[derive(Debug)]
struct Line {
    /// Its number in [`State::order`].
    turn: u64,
    waiters: VecDeque<Waiter>,
}

#[derive(Debug, Default)]
struct State {
    processes: usize,
    /// The requests at PHP-FPM, without the one that went in front.
    running: usize,
    /// Whether there is one that went in front.
    is_front_taken: bool,
    waiting: usize,
    lines: HashMap<IpAddr, Line>,
    /// How many of the running requests of a visitor nobody waits for any more.
    dropped: HashMap<IpAddr, usize>,
    /// Whose line is next. The lowest number is the first.
    order: BTreeMap<u64, IpAddr>,
    /// The length of each line. The last one is the longest.
    lengths: BTreeSet<(usize, IpAddr)>,
    /// The next number for a waiter or a turn.
    next: u64,
}

impl State {
    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Whether the dropped requests of this visitor keep half of the processes busy. PHP does
    /// not notice before it writes, so somebody who drops one after the other could have all.
    fn is_held_back(&self, who: IpAddr) -> bool {
        let dropped = self.dropped.get(&who).copied().unwrap_or(0);
        dropped >= (self.processes / 2).max(1)
    }

    /// Change the line of a visitor, and what is known about it.
    fn change<T>(&mut self, who: IpAddr, change: impl FnOnce(&mut Line) -> T) -> Option<T> {
        let line = self.lines.get_mut(&who)?;
        let before = line.waiters.len();
        let result = change(line);
        let (after, turn) = (line.waiters.len(), line.turn);
        if before != after {
            self.lengths.remove(&(before, who));
            self.waiting = self.waiting + after - before;
            if after == 0 {
                self.lines.remove(&who);
                self.order.remove(&turn);
            } else {
                self.lengths.insert((after, who));
            }
        }
        Some(result)
    }

    /// Put a request at the end of the line of its visitor. If there is no room, the longest
    /// line loses its last one, unless this line would be as long then.
    fn join(&mut self, who: IpAddr) -> Option<(u64, oneshot::Receiver<()>)> {
        let own = self.lines.get(&who).map_or(0, |line| line.waiters.len());
        if self.waiting >= self.processes.saturating_mul(FOR_EACH) {
            let &(longest, other) = self.lengths.last()?;
            if longest < own + 2 {
                return None;
            }
            self.change(other, |line| line.waiters.pop_back());
        }
        let id = self.number();
        let (tell, told) = oneshot::channel();
        if own == 0 {
            let turn = self.number();
            self.order.insert(turn, who);
            let waiters = VecDeque::new();
            self.lines.insert(who, Line { turn, waiters });
        }
        self.change(who, |line| line.waiters.push_back(Waiter { id, tell }));
        Some((id, told))
    }

    /// The first request of the line whose turn it is. That line goes to the end.
    fn first(&mut self) -> Option<Waiter> {
        // Only a few can be held back, because each of them has that many processes.
        let mut order = self.order.iter();
        let (&turn, &who) = order.find(|&(_, &who)| !self.is_held_back(who))?;
        self.order.remove(&turn);
        let turn = self.number();
        self.order.insert(turn, who);
        self.change(who, |line| {
            line.turn = turn;
            line.waiters.pop_front()
        })?
    }

    /// Give every free place to whoever is next.
    ///
    /// It says so with the lock, and whoever hears it takes that lock only later.
    fn advance(&mut self) {
        while self.running < self.processes {
            let Some(waiter) = self.first() else { return };
            // Nobody drops the other end before it left its line.
            if waiter.tell.send(()).is_ok() {
                self.running += 1;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoTurn {
    Full,
    Expired,
}

/// The queue of one PHP-FPM, for all cores together.
#[derive(Debug, Default)]
pub struct Turns(Mutex<State>);

impl Turns {
    /// For this number of processes.
    pub fn new(processes: usize) -> Self {
        let turns = Self::default();
        turns.resize(processes);
        turns
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Use another number of processes from now on. Whoever has a turn or a place keeps it.
    pub fn resize(&self, processes: usize) {
        let mut state = self.state();
        state.processes = processes;
        state.advance();
    }

    /// For how many processes it is.
    pub fn processes(&self) -> usize {
        self.state().processes
    }

    /// How many requests are at PHP-FPM, and how many wait.
    pub fn count(&self) -> (usize, usize) {
        let state = self.state();
        (
            state.running + usize::from(state.is_front_taken),
            state.waiting,
        )
    }

    /// Wait for a turn, for at most this long. One request at a time may go in `front` of all
    /// others. There is no turn if the queue is full or the time is over.
    pub async fn wait(
        self: &Arc<Self>,
        who: IpAddr,
        in_front: bool,
        longest: Duration,
    ) -> Option<Turn> {
        self.admit(who, in_front, longest).await.ok()
    }

    pub(crate) async fn admit(
        self: &Arc<Self>,
        who: IpAddr,
        in_front: bool,
        longest: Duration,
    ) -> Result<Turn, NoTurn> {
        let mut place = {
            let mut state = self.state();
            // Whoever waits beside a free place is held back.
            if state.running < state.processes && !state.is_held_back(who) {
                state.running += 1;
                drop(state);
                return Ok(self.turn(who, false));
            }
            if in_front && !state.is_front_taken {
                state.is_front_taken = true;
                drop(state);
                return Ok(self.turn(who, true));
            }
            let (id, told) = state.join(who).ok_or(NoTurn::Full)?;
            Place {
                turns: self,
                who,
                id,
                told: Some(told),
            }
        };
        let told = timeout(longest, place.told.as_mut().ok_or(NoTurn::Full)?).await;
        // Without the time, `place` gives back what it has or gets in this moment.
        let next = told.map_err(|_| NoTurn::Expired)?;
        place.told = None;
        // A shorter line displaced this request.
        next.map_err(|_| NoTurn::Full)?;
        Ok(self.turn(who, false))
    }

    fn turn(self: &Arc<Self>, who: IpAddr, is_front: bool) -> Turn {
        Turn {
            turns: Arc::clone(self),
            who,
            is_front,
            is_dropped: false,
        }
    }
}

/// The place of one request in the queue, for as long as it does not know what became of it.
struct Place<'a> {
    turns: &'a Turns,
    who: IpAddr,
    id: u64,
    told: Option<oneshot::Receiver<()>>,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let Some(mut told) = self.told.take() else {
            return;
        };
        let mut state = self.turns.state();
        let left = state.change(self.who, |line| {
            let at = line.waiters.binary_search_by_key(&self.id, |one| one.id);
            at.ok().and_then(|at| line.waiters.remove(at))
        });
        if left.flatten().is_none() && told.try_recv().is_ok() {
            // Its turn came, and nobody is there to take it.
            state.running -= 1;
            state.advance();
        }
    }
}

/// The right of one request to be at PHP-FPM. The next one gets it when this is dropped.
#[derive(Debug)]
pub struct Turn {
    turns: Arc<Turns>,
    who: IpAddr,
    is_front: bool,
    is_dropped: bool,
}

impl Turn {
    /// Whether it is one of this queue.
    pub fn is_of(&self, turns: &Arc<Turns>) -> bool {
        Arc::ptr_eq(&self.turns, turns)
    }

    /// Nobody waits for the answer any more, and PHP does not know that yet.
    pub fn drop_request(&mut self) {
        if !self.is_front && !self.is_dropped {
            self.is_dropped = true;
            *self.turns.state().dropped.entry(self.who).or_default() += 1;
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = self.turns.state();
        if self.is_dropped {
            if let Some(dropped) = state.dropped.get_mut(&self.who) {
                *dropped -= 1;
                if *dropped == 0 {
                    state.dropped.remove(&self.who);
                }
            }
        }
        if self.is_front {
            state.is_front_taken = false;
        } else {
            state.running -= 1;
            state.advance();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::task::Poll;

    use tokio::time::Instant;

    use super::*;

    type Waits<'a> = Pin<Box<dyn Future<Output = Option<Turn>> + 'a>>;

    fn visitor(number: u8) -> IpAddr {
        IpAddr::from([203, 0, 113, number])
    }

    /// Ask, and return the turn if it is there at once.
    async fn ask(turns: &Arc<Turns>, who: u8, in_front: bool) -> Result<Turn, Waits<'_>> {
        let mut waits: Waits = Box::pin(turns.wait(visitor(who), in_front, LONGEST_WAIT));
        match look(&mut waits).await {
            Some(turn) => Ok(turn.expect("it is refused")),
            None => Err(waits),
        }
    }

    /// What became of a request, if that is known now.
    async fn look(waits: &mut Waits<'_>) -> Option<Option<Turn>> {
        poll_fn(|cx| {
            Poll::Ready(match waits.as_mut().poll(cx) {
                Poll::Ready(turn) => Some(turn),
                Poll::Pending => None,
            })
        })
        .await
    }

    #[tokio::test(start_paused = true)]
    async fn visitors_take_turns_and_each_line_keeps_its_order() {
        let turns = Arc::new(Turns::new(1));
        let mut turn = Some(ask(&turns, 9, false).await.ok().unwrap());
        // The first visitor comes with four, before anybody else.
        let mut waiting = Vec::new();
        for (name, who) in [
            ("a1", 1),
            ("a2", 1),
            ("a3", 1),
            ("a4", 1),
            ("b1", 2),
            ("c1", 3),
            ("b2", 2),
        ] {
            waiting.push((name, ask(&turns, who, false).await.unwrap_err()));
        }
        assert_eq!(turns.count(), (1, 7));
        let mut served = Vec::new();
        while !waiting.is_empty() {
            drop(turn.take());
            let mut found = None;
            for (index, (_, waits)) in waiting.iter_mut().enumerate() {
                if let Some(next) = look(waits).await {
                    assert!(found.is_none(), "one at a time");
                    found = Some(index);
                    turn = next;
                }
            }
            served.push(waiting.remove(found.unwrap()).0);
        }
        assert_eq!(served, ["a1", "b1", "c1", "a2", "b2", "a3", "a4"]);
        drop(turn);
        assert_eq!(turns.count(), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_queue_takes_the_newest_of_the_longest_line_for_somebody_with_less() {
        let turns = Arc::new(Turns::new(1));
        let turn = ask(&turns, 9, false).await.ok().unwrap();
        let mut many = Vec::new();
        for _ in 0..FOR_EACH {
            many.push(ask(&turns, 1, false).await.unwrap_err());
        }
        let refused = async |who| {
            let start = Instant::now();
            let turn = turns.wait(visitor(who), false, LONGEST_WAIT).await;
            turn.is_none() && start.elapsed().is_zero()
        };
        assert!(refused(1).await, "it has the longest line itself");
        let mut others = Vec::new();
        for who in 2..=9 {
            others.push(ask(&turns, who, false).await.unwrap_err());
            assert_eq!(turns.count(), (1, FOR_EACH));
            // The last one goes, and nobody in front of it.
            assert!(look(&mut many.pop().unwrap()).await.unwrap().is_none());
            for waits in &mut many {
                assert!(look(waits).await.is_none());
            }
        }
        for waits in &mut others {
            assert!(look(waits).await.is_none());
        }
        drop((many, others));
        // With one each, everybody has as much as the newcomer.
        let mut each = Vec::new();
        for who in 0..FOR_EACH {
            each.push(
                ask(&turns, 100 + u8::try_from(who).unwrap(), false)
                    .await
                    .unwrap_err(),
            );
        }
        assert!(refused(1).await);
        for waits in &mut each {
            assert!(look(waits).await.is_none());
        }
        drop((each, turn));
        assert_eq!(turns.count(), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn failure_reasons_for_a_full_queue_and_a_long_wait() {
        let turns = Arc::new(Turns::new(1));
        let _turn = ask(&turns, 9, false).await.ok().unwrap();
        let mut waiting = Vec::new();
        for _ in 0..FOR_EACH {
            waiting.push(ask(&turns, 1, false).await.unwrap_err());
        }
        let full = turns.admit(visitor(1), false, LONGEST_WAIT).await;
        drop(waiting);
        let late = turns.admit(visitor(1), false, LONGEST_WAIT).await;
        assert_eq!(full.unwrap_err(), NoTurn::Full);
        assert_eq!(late.unwrap_err(), NoTurn::Expired);
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_waits_longer_than_the_limit() {
        let turns = Arc::new(Turns::new(1));
        let turn = ask(&turns, 1, false).await.ok().unwrap();
        let start = Instant::now();
        assert!(turns.wait(visitor(2), false, LONGEST_WAIT).await.is_none());
        assert_eq!(start.elapsed(), LONGEST_WAIT);
        assert_eq!(turns.count(), (1, 0));
        drop(turn);
        assert_eq!(turns.count(), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn only_one_goes_in_front_and_it_takes_no_place() {
        for processes in [1, 4] {
            let turns = Arc::new(Turns::new(processes));
            let mut all = Vec::new();
            for _ in 0..processes {
                // While there is a place, the one in front is not needed.
                all.push(ask(&turns, 1, true).await.ok().unwrap());
            }
            let waits = ask(&turns, 1, false).await.unwrap_err();
            let front = ask(&turns, 2, true).await.ok().unwrap();
            let second = ask(&turns, 3, true).await.unwrap_err();
            assert_eq!(turns.count(), (processes + 1, 2));
            // Nobody else gets its place.
            drop(front);
            assert_eq!(turns.count(), (processes, 2));
            drop((waits, second, all));
            assert_eq!(turns.count(), (0, 0));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn dropped_requests_of_one_visitor_never_keep_the_others_away() {
        for (processes, most) in [(1, 1), (2, 1), (3, 1), (4, 2), (8, 4)] {
            let turns = Arc::new(Turns::new(processes));
            let mut dropped = Vec::new();
            let waits = loop {
                match ask(&turns, 1, false).await {
                    Ok(mut turn) => {
                        turn.drop_request();
                        // Saying it twice counts once.
                        turn.drop_request();
                        dropped.push(turn);
                    }
                    Err(waits) => break waits,
                }
            };
            assert_eq!(dropped.len(), most, "{processes}");
            let mut others = Vec::new();
            for _ in most..processes {
                others.push(ask(&turns, 2, false).await.ok().unwrap());
            }
            assert_eq!(turns.count(), (processes, 1));
            let mut other = ask(&turns, 2, false).await.unwrap_err();
            // One end of PHP is enough for both to go on.
            drop(dropped.pop());
            let mut waits = waits;
            let first = look(&mut waits).await.flatten();
            assert!(first.is_some(), "its line was first");
            drop(first);
            assert!(look(&mut other).await.flatten().is_some());
            drop((dropped, others, waits, other));
            assert_eq!(turns.count(), (0, 0));
            assert!(turns.state().dropped.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn another_number_of_processes_counts_at_once() {
        let turns = Arc::new(Turns::new(1));
        let first = ask(&turns, 1, false).await.ok().unwrap();
        let mut second = ask(&turns, 1, false).await.unwrap_err();
        let mut third = ask(&turns, 1, false).await.unwrap_err();
        turns.resize(2);
        let second = look(&mut second).await.flatten().unwrap();
        turns.resize(1);
        drop(first);
        assert!(look(&mut third).await.is_none(), "one is still too many");
        drop(second);
        assert!(look(&mut third).await.flatten().is_some());
    }

    /// Whatever happens in whatever order: never more at PHP than allowed, nobody waits beside
    /// a free place without a reason, and nothing is left at the end.
    #[tokio::test(start_paused = true)]
    async fn no_order_of_events_loses_a_place_or_gives_one_too_many() {
        for seed in 1..=300_u64 {
            let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut roll = |most: usize| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                usize::try_from(random >> 33).unwrap() % most
            };
            let mut processes = 1 + roll(4);
            // Those from before a smaller number go on.
            let mut allowed = processes;
            let turns = Arc::new(Turns::new(processes));
            let (mut running, mut waiting) = (Vec::<Turn>::new(), Vec::<Waits>::new());
            for _ in 0..400 {
                match roll(12) {
                    0..=4 => {
                        let who = u8::try_from(roll(5)).unwrap();
                        let in_front = roll(8) == 0;
                        waiting.push(Box::pin(turns.wait(visitor(who), in_front, LONGEST_WAIT)));
                    }
                    5..=7 if !running.is_empty() => drop(running.swap_remove(roll(running.len()))),
                    // Some know of their turn already, and leave before they take it.
                    8 if !waiting.is_empty() => drop(waiting.swap_remove(roll(waiting.len()))),
                    9 if !running.is_empty() => {
                        let index = roll(running.len());
                        running[index].drop_request();
                    }
                    10 => {
                        processes = 1 + roll(4);
                        turns.resize(processes);
                    }
                    11 => tokio::time::advance(Duration::from_secs(1)).await,
                    _ => {}
                }
                if roll(3) > 0 {
                    let mut left = Vec::new();
                    for mut waits in waiting.drain(..) {
                        match look(&mut waits).await {
                            None => left.push(waits),
                            Some(turn) => running.extend(turn),
                        }
                    }
                    waiting = left;
                }
                let state = turns.state();
                allowed = allowed.min(state.running).max(processes);
                assert!(state.running <= allowed, "{seed}");
                assert!(running.len() <= state.running + usize::from(state.is_front_taken));
                assert!(state.waiting <= allowed * FOR_EACH);
                let may_go = |who: &IpAddr| !state.is_held_back(*who);
                let has_place = state.running < state.processes;
                assert!(!has_place || !state.lines.keys().any(may_go), "{seed}");
                let lengths: usize = state.lines.values().map(|line| line.waiters.len()).sum();
                assert_eq!(lengths, state.waiting);
                assert_eq!(state.lines.len(), state.order.len());
                assert_eq!(state.lines.len(), state.lengths.len());
            }
            drop((running, waiting));
            let state = turns.state();
            assert_eq!((state.running, state.waiting), (0, 0), "{seed}");
            assert!(!state.is_front_taken && state.dropped.is_empty());
            assert!(state.lines.is_empty() && state.order.is_empty() && state.lengths.is_empty());
        }
    }

    /// The cores ask, leave and end at the same time.
    #[test]
    fn many_cores_never_have_more_turns_than_processes() {
        const PROCESSES: usize = 3;
        let turns = Arc::new(Turns::new(PROCESSES));
        let running = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for core in 0..4_u8 {
                let (turns, running) = (&turns, &running);
                scope.spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread();
                    let runtime = { runtime }.enable_time().build().unwrap();
                    runtime.block_on(async {
                        let one = |number: u32| async move {
                            // Some do not want to wait at all.
                            let longest = Duration::from_micros(u64::from(number % 7) * 300);
                            let who = visitor(core * 8 + u8::try_from(number % 8).unwrap());
                            let Some(turn) = turns.wait(who, false, longest).await else {
                                return;
                            };
                            let order = std::sync::atomic::Ordering::SeqCst;
                            assert!(running.fetch_add(1, order) < PROCESSES);
                            tokio::task::yield_now().await;
                            running.fetch_sub(1, order);
                            drop(turn);
                        };
                        for round in 0..300_u32 {
                            let tasks = (0..8).map(|at| one(round * 8 + at));
                            let mut tasks: Vec<_> = tasks.map(Box::pin).collect();
                            poll_fn(|cx| {
                                tasks.retain_mut(|task| task.as_mut().poll(cx).is_pending());
                                if tasks.is_empty() {
                                    Poll::Ready(())
                                } else {
                                    Poll::Pending
                                }
                            })
                            .await;
                        }
                    });
                });
            }
        });
        assert_eq!(turns.count(), (0, 0));
    }
}
