//! Which counter belongs to a line of the log. The library and the server on real sockets
//! compare both, so neither can say something else than the other.

/// A part of the line, and the label of its counter. The first one that fits counts.
const NAMES: [(&str, &str); 46] = [
    ("does not listen on ", "not_listening"),
    ("did not take the connection in time", "not_accepted"),
    (" cannot be reached", "unreachable"),
    (" belongs to another site now", "port_moved"),
    ("the system has no free port left", "no_local_port"),
    ("the system has no file left to connect", "no_file"),
    ("Pitu could not use the connection to ", "unsent"),
    (" closed the connection before it answered", "closed"),
    ("Pitu refused the answer of ", "invalid_answer"),
    (" sent too many headers, or too large", "headers_too_large"),
    (" broke off in the headers", "headers_cut_off"),
    (" sent less than its Content-Length", "answer_too_short"),
    (" did not send a valid HTTP answer", "not_http"),
    ("invalid or conflicting Content-Length", "invalid_length"),
    (" tried to switch protocols", "unasked_upgrade"),
    ("Pitu could not send an answer", "cannot_send"),
    ("Pitu could not pass a request on to ", "not_sent"),
    ("the request did not reach ", "not_read"),
    (" did not answer in time", "no_answer"),
    (" broke off in the middle", "answer_cut_off"),
    (" sent an invalid body", "invalid_body"),
    ("could not read the request body from disk", "upload_lost"),
    ("Pitu has no right to read a file", "file_refused"),
    ("the disk did not find a file", "file_slow"),
    ("Pitu could not read a file", "file_unread"),
    ("a file of the public folder changed", "file_cut_off"),
    (" is busy, and its queue is full", "php_backlog_full"),
    (" seconds in the queue for ", "queue_timeout"),
    ("the queue for ", "queue_full"),
    ("Pitu could not find the socket", "socket_missing"),
    ("Pitu has no right to ", "connect_not_allowed"),
    ("cannot be used, see the last reload", "php_unusable"),
    ("hold as much memory as they may", "body_memory_full"),
    ("the disk has no room for a large body", "disk_full"),
    ("one visitor has several large bodies", "visitor_disk_full"),
    ("Pitu could not keep a large body", "body_not_saved"),
    ("max_connections is ", "server_full"),
    ("max_connections_per_ip is ", "too_many_connections"),
    ("max_requests_per_ip is ", "too_many_requests"),
    (
        "a visitor behind a proxy dropped",
        "visitor_dropped_requests",
    ),
    (
        "on one connection of a proxy dropped",
        "connection_dropped_requests",
    ),
    ("did not say who the visitor is", "proxy_names_no_visitor"),
    ("over plain HTTP across the internet", "proxy_without_https"),
    ("More requests failed than the log", "others"),
    ("it has no file descriptor left", "no_file_for_visitors"),
    ("the system gives it none", "no_visitors"),
];

/// The label for a line, if it is about a failure, and how many failures the line stands for.
pub fn counted(line: &str) -> Option<(&'static str, u64)> {
    if line.contains(": PHP wrote: ") {
        return None;
    }
    let (_, label) = NAMES.iter().find(|(part, _)| line.contains(part))?;
    let more = line.rsplit_once(", and ").and_then(|(_, end)| {
        let (number, _) = end.split_once(" more in the last ")?;
        number.replace(',', "").parse().ok()
    });
    Some((label, more.unwrap_or(1)))
}
