//! The list of connections that wait for a request.

use std::time::Duration;

use pitu_http::{Connection, Idle};
use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::invariants::{Step, Wire};

/// A connection that can be told apart from others by the bytes it takes.
fn wire(name: usize, steps: impl IntoIterator<Item = Step>) -> Connection<Wire> {
    let wire = Wire::new(steps, usize::MAX);
    wire.heard().lock().unwrap().resize(name, 0);
    Connection::new(wire)
}

fn name(connection: Option<Connection<Wire>>) -> Option<usize> {
    connection.map(|connection| connection.get_ref().heard().lock().unwrap().len())
}

#[test]
fn the_newest_connection_is_used_and_the_oldest_is_closed() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut idle = Idle::new(5);
    for (port, seconds) in [(1, 0), (2, 2), (1, 3), (2, 4), (1, 5)] {
        idle.put(
            port,
            at(seconds),
            wire(usize::try_from(seconds).unwrap(), []),
        );
    }
    assert_eq!(name(idle.take(&3)), None);
    assert_eq!(name(idle.take(&1)), Some(5));
    assert_eq!(idle.len(), 4);
    assert!(idle.evict());
    idle.tidy(at(3), |_| true);
    // 0 was evicted, 2 expired, and 3 was still in time.
    assert_eq!(idle.len(), 2);
    assert_eq!(name(idle.take(&1)), Some(3));
    assert_eq!(name(idle.take(&1)), None);
    assert_eq!(name(idle.take(&2)), Some(4));
    assert_eq!(name(idle.take(&2)), None);
    assert!(idle.is_empty() && !idle.evict());
}

#[test]
fn there_are_never_more_than_allowed() {
    let start = Instant::now();
    let mut idle = Idle::new(3);
    for number in 0..10 {
        let time = start + Duration::from_secs(number);
        let number = usize::try_from(number).unwrap();
        idle.put(number % 2, time, wire(number, []));
        assert!(idle.len() <= 3);
    }
    assert_eq!(name(idle.take(&1)), Some(9));
    // Only 7 and 8 are left, and nobody wants the even ones any more.
    idle.tidy(start, |&kind| kind == 1);
    assert_eq!((idle.len(), name(idle.take(&1))), (1, Some(7)));
    for number in 0..3 {
        idle.put(1, start, wire(number, []));
    }
    idle.limit(1);
    assert_eq!((idle.len(), name(idle.take(&1))), (1, Some(2)));
    let mut none = Idle::new(0);
    none.put(1, start, wire(1, []));
    assert!(none.is_empty() && none.take(&1).is_none());
}

#[test]
fn tidy_checks_each_occupied_port_once() {
    use std::cell::Cell;

    let now = Instant::now();
    let checks = [const { Cell::new(0) }; 20];
    let mut idle = Idle::new(160);
    for port in 0..checks.len() {
        for _ in 0..8 {
            idle.put(port, now, wire(0, []));
        }
    }
    idle.tidy(now, |&port| {
        checks[port].set(checks[port].get() + 1);
        port % 2 == 0
    });
    assert_eq!(checks.map(Cell::into_inner), [1; 20]);
    assert_eq!(idle.len(), 80);
}

#[test]
fn lowering_the_limit_does_not_copy_a_port_for_each_connection_closed() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COPIES: AtomicUsize = AtomicUsize::new(0);

    #[derive(Eq, PartialEq, Hash)]
    struct Port(usize);

    impl Clone for Port {
        fn clone(&self) -> Self {
            COPIES.fetch_add(1, Ordering::Relaxed);
            Self(self.0)
        }
    }

    let start = Instant::now();
    let mut idle = Idle::new(128);
    for number in 0..128 {
        let at = start + Duration::from_secs(u64::try_from(number).unwrap());
        idle.put(Port(number % 16), at, wire(number, []));
    }
    idle.limit(10);
    let copies = COPIES.load(Ordering::Relaxed);
    assert!(copies <= 16, "{copies} copies for 16 ports");
    assert_eq!(idle.len(), 10);
    for number in 118..128 {
        assert_eq!(name(idle.take(&Port(number % 16))), Some(number));
    }
    assert!(idle.is_empty());
}

#[test]
fn a_connection_that_closed_or_spoke_is_passed_over() {
    let now = Instant::now();
    let mut idle = Idle::new(10);
    idle.put(1, now, wire(1, []));
    idle.put(1, now, wire(2, [Step::Close]));
    idle.put(
        1,
        now,
        wire(3, [Step::Say(b"HTTP/1.1 200 OK\r\n\r\n".to_vec())]),
    );
    assert_eq!(name(idle.take(&1)), Some(1));
    assert!(idle.is_empty());
    idle.put(1, now, wire(2, [Step::Close]));
    assert_eq!(name(idle.take(&1)), None);
    assert!(idle.is_empty());
    // Nobody has to ask for it.
    idle.put(1, now, wire(1, []));
    idle.put(1, now, wire(2, [Step::Close]));
    idle.tidy(now, |_| true);
    assert_eq!((idle.len(), name(idle.take(&1))), (1, Some(1)));
}

#[test]
fn one_request_does_not_clear_a_full_pool_after_a_restart() {
    let now = Instant::now();
    for most in [8, 1_000] {
        let mut idle = Idle::new(most);
        for _ in 0..most {
            idle.put(1, now, wire(0, [Step::Close]));
        }
        assert!(idle.take(&1).is_none());
        assert_eq!(idle.len(), most - 4);
        // The new connection also has to expire if no further request comes.
        idle.put(1, now, wire(1, []));
        idle.tidy(now, |_| true);
        assert_eq!(idle.len(), 1);
        idle.tidy(now + Duration::from_secs(1), |_| true);
        assert!(idle.is_empty());
        assert!(!idle.evict());
    }
}

#[test]
fn connections_left_for_later_still_count_towards_the_limit() {
    let now = Instant::now();
    let mut idle = Idle::new(8);
    idle.put(1, now, wire(1, []));
    for _ in 0..7 {
        idle.put(1, now, wire(2, [Step::Say(vec![1])]));
    }
    assert!(idle.take(&1).is_none());
    assert_eq!(idle.len(), 4);
    idle.limit(4);
    idle.put(2, now + Duration::from_secs(1), wire(3, []));
    assert_eq!(idle.len(), 4);
    // The oldest was evicted. Only the new connection is usable.
    assert!(idle.take(&1).is_none());
    assert_eq!(name(idle.take(&2)), Some(3));
    assert!(idle.is_empty());
}

#[test]
fn a_connection_that_waits_has_no_buffer() {
    let socket = size_of::<TcpStream>();
    assert_eq!(size_of::<Connection<TcpStream>>(), socket);
}
