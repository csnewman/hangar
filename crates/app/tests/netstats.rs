//! What the connections carry, counted by environment and kind, and how
//! the connection's details write sizes and rates.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use hangar_app::netpanel::{bytes, rate, saved};
use hangar_app::netstats::{self, Counted, Counts, Kind};

#[test]
fn sockets_count_into_their_environments_meter() {
    let url = "wss://hangar.example.com/api/v1/environments/e1/terminal?cols=80&rows=24";
    let m = netstats::meter_for(url).expect("a terminal's meter");
    m.opened(true);
    m.sent(100);
    m.received(2000);
    m.received_plain(16000);
    m.dropped("no response for 25s");
    m.resumed();
    let code = netstats::meter_for("https://hangar.example.com/api/v1/environments/e1/code")
        .expect("the Code service's meter");
    code.opened(true);
    code.received(50);
    assert!(netstats::meter_for("https://hangar.example.com/api/v1/me").is_none());
    assert!(
        netstats::meter_for("https://hangar.example.com/api/v1/environments/e1/logs/console")
            .is_none()
    );

    let all = netstats::environment("hangar.example.com", "e1");
    let get = |k: Kind| all.iter().find(|(kind, _)| *kind == k).unwrap().1.clone();
    let t = get(Kind::Terminal);
    assert_eq!((t.sent, t.received, t.received_plain), (100, 2000, 16000));
    assert_eq!((t.opened, t.dropped, t.resumed, t.open), (1, 1, 1, 1));
    assert!(t.wire);
    assert_eq!(t.last_drop.unwrap().1, "no response for 25s");
    assert_eq!(get(Kind::Code).received, 50);
    assert_eq!(get(Kind::Desktop), Counts::default());
    // Another environment, or another place, counts apart.
    let other = netstats::environment("hangar.example.com", "e2");
    assert!(other.iter().all(|(_, c)| *c == Counts::default()));
}

#[test]
fn counts_add_up_keeping_the_latest_drop() {
    let a = netstats::meter("p", "add", Kind::Terminal);
    let b = netstats::meter("p", "add", Kind::Code);
    a.opened(false);
    a.dropped("first");
    std::thread::sleep(std::time::Duration::from_millis(5));
    b.opened(true);
    b.dropped("second");
    b.closed();
    b.paused(true);
    a.paused(true);
    a.paused(false);
    let mut t = Counts::default();
    for (_, c) in netstats::environment("p", "add") {
        t.add(&c);
    }
    assert_eq!((t.opened, t.dropped), (2, 2));
    assert_eq!(t.open, 0);
    assert_eq!(t.paused, 1);
    assert!(t.wire);
    assert_eq!(t.last_drop.unwrap().1, "second");
}

#[test]
fn a_counted_stream_counts_both_ways() {
    let ln = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = ln.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = ln.accept().unwrap();
        let mut b = [0; 5];
        s.read_exact(&mut b).unwrap();
        s.write_all(b"hello, world").unwrap();
    });
    let m = netstats::meter("p", "stream", Kind::Desktop);
    let mut c = Counted::new(TcpStream::connect(addr).unwrap(), Some(m.clone()));
    c.write_all(b"hello").unwrap();
    let mut got = [0; 12];
    c.read_exact(&mut got).unwrap();
    server.join().unwrap();
    let n = m.read();
    assert_eq!((n.sent, n.received), (5, 12));
}

#[test]
fn sizes_and_rates_read_as_people_expect() {
    assert_eq!(bytes(0), "0 B");
    assert_eq!(bytes(1023), "1023 B");
    assert_eq!(bytes(1024), "1.0 KiB");
    assert_eq!(bytes(48 * 1024 + 512), "48.5 KiB");
    assert_eq!(bytes(300 * 1024), "300 KiB");
    assert_eq!(bytes(5 * 1024 * 1024 / 2), "2.5 MiB");
    assert_eq!(bytes(3 << 30), "3.0 GiB");
    assert_eq!(rate(0.), "0.0 KiB/s");
    assert_eq!(rate(12.4 * 1024.), "12.4 KiB/s");
    assert_eq!(rate(250. * 1024.), "250 KiB/s");
    assert_eq!(saved(1000, 130), Some(87));
    assert_eq!(saved(100, 100), None);
    assert_eq!(saved(0, 0), None);
}
