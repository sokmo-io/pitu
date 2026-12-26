//! Threads that wait for the disk, so that those of the connections do not.
//!
//! There are a few for the whole server. They start when there is work and stay. Whoever gives
//! them work can stop waiting at any time. Work that nobody waits for any more is not begun, and
//! gives back at once what it holds, such as an open file.
//! A disk that hangs holds up these threads and nobody else, and not the end of the server.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::{io, thread};

use tokio::sync::oneshot;

/// So many pieces of new work wait at most. With a disk that hangs, there would be more and
/// more.
const MOST_WAITING: usize = 1_024;

type Job = Box<dyn FnOnce() + Send>;

/// The threads, and what waits for them.
#[derive(Debug)]
pub struct Disk {
    shared: Arc<Shared>,
    most: usize,
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    news: Condvar,
}

#[derive(Default)]
struct State {
    /// By their numbers, so the oldest is the first.
    jobs: BTreeMap<u64, Job>,
    /// The number of the next one.
    next: u64,
    threads: usize,
    /// Those that wait for work.
    idle: usize,
    is_over: bool,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { jobs, threads, .. } = self;
        write!(f, "{} jobs for {threads} threads", jobs.len())
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self) {
        let mut state = self.state();
        while !state.is_over {
            if let Some((_, job)) = state.jobs.pop_first() {
                drop(state);
                // Whoever waits for it sees that there is no result.
                let _ = catch_unwind(AssertUnwindSafe(job));
                state = self.state();
            } else {
                state.idle += 1;
                state = self
                    .news
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                state.idle -= 1;
            }
        }
    }
}

impl Disk {
    /// Use at most this number of threads.
    pub fn new(threads: usize) -> Self {
        Self {
            shared: Arc::default(),
            most: threads.max(1),
        }
    }

    /// Begin something new on one of the threads.
    ///
    /// # Errors
    ///
    /// Returns an error if too much waits already, or if the system has no thread.
    pub fn begin<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<Work<T>> {
        self.give(MOST_WAITING, work)
    }

    /// Go on with something that has begun. It is never refused for want of room, because
    /// each request that has begun has one piece of work at most.
    ///
    /// # Errors
    ///
    /// Returns an error if the system has no thread.
    pub fn go_on<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<Work<T>> {
        self.give(usize::MAX, work)
    }

    fn give<T: Send + 'static>(
        &self,
        room: usize,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<Work<T>> {
        let (result, waiting) = oneshot::channel();
        let job = Box::new(move || {
            if !result.is_closed() {
                let _ = result.send(work());
            }
        });
        let mut state = self.shared.state();
        if state.jobs.len() >= room {
            return Err(io::Error::other("the disk has too much to do"));
        }
        if state.idle <= state.jobs.len() && state.threads < self.most {
            let shared = Arc::clone(&self.shared);
            let name = "disk".to_owned();
            let started = thread::Builder::new()
                .name(name)
                .spawn(move || shared.work());
            match started {
                Ok(_) => state.threads += 1,
                Err(error) if state.threads == 0 => return Err(error),
                // The others do it, a little later.
                Err(_) => {}
            }
        }
        let number = state.next;
        state.next += 1;
        state.jobs.insert(number, job);
        drop(state);
        self.shared.news.notify_one();
        Ok(Work {
            result: waiting,
            job: Some((Arc::clone(&self.shared), number)),
        })
    }
}

impl Drop for Disk {
    /// Nobody waits for a thread that waits for the disk.
    fn drop(&mut self) {
        let mut state = self.shared.state();
        state.is_over = true;
        let left = std::mem::take(&mut state.jobs);
        drop(state);
        self.shared.news.notify_all();
        if !left.is_empty() {
            // It can hold open files, and closing one can take as long as the disk does.
            let _ = thread::Builder::new().spawn(move || drop(left));
        }
    }
}

/// The result of some work, as soon as it is there. Dropping it takes back work that has not
/// begun.
#[derive(Debug)]
pub struct Work<T> {
    result: oneshot::Receiver<T>,
    /// Where it waits, until there is a result.
    job: Option<(Arc<Shared>, u64)>,
}

impl<T> Work<T> {
    /// Let the thread come to it without anybody who waits. It is not done then, but what it
    /// holds is given back there and not here.
    pub fn leave(mut self) {
        self.job = None;
    }
}

impl<T> Future for Work<T> {
    type Output = io::Result<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let result = ready!(Pin::new(&mut self.result).poll(cx));
        self.job = None;
        Poll::Ready(
            result.map_err(|_| io::Error::other("the work on the disk ended without a result")),
        )
    }
}

impl<T> Drop for Work<T> {
    fn drop(&mut self) {
        if let Some((shared, number)) = self.job.take() {
            // What it holds is given back when nobody waits for the lock any more.
            let job = shared.state().jobs.remove(&number);
            drop(job);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use super::*;

    #[tokio::test]
    async fn work_is_done_on_a_few_threads_that_are_used_again() {
        let disk = Disk::new(2);
        assert_eq!(disk.shared.state().threads, 0);
        for number in 0..50 {
            let work = disk.begin(move || (number, thread::current().name().map(str::to_owned)));
            assert_eq!(work.unwrap().await.unwrap(), (number, Some("disk".into())));
        }
        assert!(disk.shared.state().threads <= 2);
    }

    #[tokio::test]
    async fn work_that_nobody_waits_for_is_not_begun() {
        let disk = Disk::new(1);
        let (open, gate) = mpsc::channel::<()>();
        let held = disk.begin(move || gate.recv()).unwrap();
        let done = Arc::new(AtomicUsize::new(0));
        let count = || {
            let done = Arc::clone(&done);
            move || done.fetch_add(1, Ordering::Relaxed)
        };
        drop(disk.begin(count()).unwrap());
        let last = disk.begin(count()).unwrap();
        open.send(()).unwrap();
        held.await.unwrap().unwrap();
        // This one would have found 1 before it.
        assert_eq!(last.await.unwrap(), 0);
    }

    #[tokio::test]
    async fn work_that_nobody_waits_for_gives_back_what_it_holds() {
        let disk = Disk::new(1);
        let (_open, gate) = mpsc::channel::<()>();
        let (began, begins) = mpsc::channel();
        let held = disk.begin(move || {
            began.send(()).unwrap();
            gate.recv()
        });
        begins.recv().unwrap();
        let file = Arc::new(());
        let (first, second) = (Arc::clone(&file), Arc::clone(&file));
        let first = disk.begin(move || drop(first)).unwrap();
        let second = disk.go_on(move || drop(second)).unwrap();
        assert_eq!(Arc::strong_count(&file), 3);
        drop((first, second));
        // The thread is still busy with something else.
        assert_eq!(Arc::strong_count(&file), 1);
        assert_eq!(disk.shared.state().jobs.len(), 0);
        drop(held);
    }

    #[test]
    fn what_is_left_behind_is_given_back_on_the_thread() {
        struct Tells(mpsc::Sender<Option<String>>);
        impl Drop for Tells {
            fn drop(&mut self) {
                let _ = self.0.send(thread::current().name().map(str::to_owned));
            }
        }
        let disk = Disk::new(1);
        let (tells, told) = mpsc::channel();
        let tells = Tells(tells);
        disk.go_on(move || drop(tells)).unwrap().leave();
        assert_eq!(told.recv().unwrap(), Some("disk".into()));
    }

    /// It can be an open file, and closing it can take as long as the disk does.
    #[test]
    fn the_end_leaves_what_waits_to_another_thread() {
        struct Tells(mpsc::Sender<thread::ThreadId>);
        impl Drop for Tells {
            fn drop(&mut self) {
                let _ = self.0.send(thread::current().id());
            }
        }
        let disk = Disk::new(1);
        let (_open, gate) = mpsc::channel::<()>();
        let (began, begins) = mpsc::channel();
        let held = disk.begin(move || {
            began.send(()).unwrap();
            gate.recv()
        });
        begins.recv().unwrap();
        let (tells, told) = mpsc::channel();
        let tells = Tells(tells);
        disk.go_on(move || drop(tells)).unwrap().leave();
        drop(disk);
        assert_ne!(told.recv().unwrap(), thread::current().id());
        drop(held);
    }

    #[tokio::test]
    async fn a_disk_that_hangs_takes_only_so_much_new_work() {
        let disk = Disk::new(1);
        let (open, gate) = mpsc::channel::<()>();
        let (began, begins) = mpsc::channel();
        let held = disk.begin(move || {
            began.send(()).unwrap();
            gate.recv()
        });
        begins.recv().unwrap();
        let mut waiting: Vec<_> = (0..MOST_WAITING)
            .map(|_| disk.begin(|| ()).unwrap())
            .collect();
        assert!(disk.begin(|| ()).is_err());
        // Whoever leaves makes room.
        waiting.pop();
        waiting.push(disk.begin(|| ()).unwrap());
        assert!(disk.begin(|| ()).is_err());
        let last = disk.go_on(|| 7).unwrap();
        open.send(()).unwrap();
        held.unwrap().await.unwrap().unwrap();
        assert_eq!(last.await.unwrap(), 7);
        assert_eq!(disk.begin(|| 8).unwrap().await.unwrap(), 8);
    }

    #[tokio::test]
    async fn work_that_fails_ends_alone() {
        let disk = Disk::new(1);
        let failed = disk.begin(|| std::panic::resume_unwind(Box::new(())));
        let result: io::Result<()> = failed.unwrap().await;
        assert!(result.is_err());
        assert_eq!(disk.begin(|| 1).unwrap().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn the_end_waits_for_nobody() {
        let disk = Disk::new(1);
        let (_open, gate) = mpsc::channel::<()>();
        let (began, begins) = mpsc::channel();
        let held = disk.begin(move || {
            began.send(()).unwrap();
            gate.recv()
        });
        begins.recv().unwrap();
        let waiting = disk.begin(|| ()).unwrap();
        // This test would never end.
        drop(disk);
        assert!(waiting.await.is_err());
        drop(held);
    }
}
