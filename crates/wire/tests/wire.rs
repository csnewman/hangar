use std::time::{Duration, Instant};

use hangar_wire::{
    ACK_AFTER, ACK_BYTES, Codec, Frame, Inbox, Message, Outbox, VERSION, offer, parse, with,
};

fn pass(from: &mut Codec, to: &mut Codec, m: &Message) -> Vec<u8> {
    let wire = from.encode(m);
    assert_eq!(to.decode(&wire).unwrap(), Frame::Message(m.clone()));
    wire
}

#[test]
fn messages_arrive_as_they_were_sent() {
    let (mut a, mut b) = (Codec::new(true, 1 << 20), Codec::new(true, 1 << 20));
    let long = "a terminal's line, much like the one before it\r\n".repeat(50);
    for m in [
        Message::Binary(vec![]),
        Message::Binary(b"i".to_vec()),
        Message::Text("{\"session\":{\"id\":\"x\"}}".into()),
        Message::Text(long.clone()),
        Message::Binary(long.clone().into_bytes()),
        Message::Binary((0..=255u8).cycle().take(100_000).collect()),
        Message::Close(1000, "the shell exited".into()),
        Message::Close(1013, String::new()),
    ] {
        pass(&mut a, &mut b, &m);
    }
}

#[test]
fn a_stream_compresses_what_it_has_seen_before() {
    let (mut a, mut b) = (Codec::new(true, 1 << 20), Codec::new(true, 1 << 20));
    let screen = "\x1b[2K\x1b[1G✻ Working… (12s · esc to interrupt)\x1b[0m\r\n".repeat(4);
    let first = pass(
        &mut a,
        &mut b,
        &Message::Binary(screen.clone().into_bytes()),
    );
    let again = pass(
        &mut a,
        &mut b,
        &Message::Binary(screen.clone().into_bytes()),
    );
    assert!(
        first.len() < screen.len() / 2,
        "{} of {}",
        first.len(),
        screen.len()
    );
    assert!(
        again.len() < first.len() / 4,
        "{} then {}",
        first.len(),
        again.len()
    );
    let c = a.counts();
    assert_eq!(c.out_plain, 2 * screen.len() as u64);
    assert_eq!(c.out_wire, (first.len() + again.len()) as u64);
    assert_eq!(b.counts().in_wire, c.out_wire);
    assert_eq!(b.counts().in_plain, c.out_plain);
}

#[test]
fn short_messages_go_as_they_are() {
    let (mut a, mut b) = (Codec::new(true, 1 << 20), Codec::new(true, 1 << 20));
    let wire = pass(&mut a, &mut b, &Message::Binary(b"ia".to_vec()));
    assert_eq!(wire, b"bia");
}

#[test]
fn a_codec_told_not_to_compress_does_not() {
    let (mut a, mut b) = (Codec::new(false, 1 << 20), Codec::new(true, 1 << 20));
    let m = Message::Binary(vec![7; 10_000]);
    assert_eq!(pass(&mut a, &mut b, &m).len(), 10_001);
}

#[test]
fn a_message_inflating_past_the_limit_is_refused() {
    let mut a = Codec::new(true, 1 << 20);
    let mut b = Codec::new(true, 1000);
    let wire = a.encode(&Message::Binary(vec![0; 5000]));
    assert!(wire.len() < 100);
    assert!(b.decode(&wire).is_err());
}

#[test]
fn acknowledgements_and_nonsense() {
    let (mut a, mut b) = (Codec::new(true, 1 << 20), Codec::new(true, 1 << 20));
    let wire = a.ack(1 << 40);
    assert_eq!(b.decode(&wire).unwrap(), Frame::Ack(1 << 40));
    assert!(b.decode(&[]).is_err());
    assert!(b.decode(b"a\0\0").is_err());
    assert!(b.decode(b"zzz").is_err());
    assert!(b.decode(b"T\xff\xff\xff").is_err());
    assert!(b.decode(b"t\xff").is_err());
}

#[test]
fn an_outbox_keeps_what_is_not_acknowledged() {
    let mut out = Outbox::default();
    for i in 1..=5u8 {
        assert_eq!(out.push(Message::Binary(vec![i; i as usize])), i as u64);
    }
    assert_eq!((out.sent(), out.acked(), out.kept_bytes()), (5, 0, 15));
    assert!(out.ack(2));
    assert_eq!((out.acked(), out.kept_bytes()), (2, 12));
    assert_eq!(out.get(2), None);
    assert_eq!(out.get(3), Some(&Message::Binary(vec![3; 3])));
    assert_eq!(out.get(5), Some(&Message::Binary(vec![5; 5])));
    assert_eq!(out.get(6), None);
    assert!(out.can_follow(2) && out.can_follow(5));
    assert!(!out.can_follow(1) && !out.can_follow(6));
    // An acknowledgement behind the last changes nothing; one beyond what
    // was sent is wrong.
    assert!(out.ack(1));
    assert_eq!(out.acked(), 2);
    assert!(!out.ack(6));
    assert!(out.ack(5));
    assert_eq!((out.acked(), out.kept_bytes()), (5, 0));
}

#[test]
fn an_inbox_owes_an_acknowledgement_after_a_while_or_a_lot() {
    let t = Instant::now();
    let mut inbox = Inbox::default();
    assert!(!inbox.due(t) && inbox.due_at().is_none());
    inbox.arrived(10, t);
    assert!(inbox.owed() && !inbox.due(t));
    assert_eq!(inbox.due_at(), Some(t + ACK_AFTER));
    assert!(inbox.due(t + ACK_AFTER));
    assert_eq!(inbox.ack(), 1);
    assert!(!inbox.owed());
    inbox.arrived(ACK_BYTES, t + Duration::from_millis(1));
    assert!(inbox.due(t + Duration::from_millis(1)));
    assert_eq!(inbox.ack(), 2);
    let resumed = Inbox::at(40);
    assert_eq!(resumed.received(), 40);
    assert!(!resumed.owed());
}

#[test]
fn a_session_is_taken_up_by_another_socket() {
    let t = Instant::now();
    let mut out = Outbox::default();
    let mut inbox = Inbox::default();
    let (mut a, mut b) = (Codec::new(true, 1 << 20), Codec::new(true, 1 << 20));
    let line = |i: u32| {
        Message::Binary(format!("line {i} of the shell's output, at length\r\n").into_bytes())
    };
    // Ten sent; the receiver has the first six and acknowledges four, then
    // the socket drops with the rest in flight.
    for i in 1..=10 {
        let n = out.push(line(i));
        let wire = a.encode(out.get(n).unwrap());
        if i <= 6 {
            assert_eq!(b.decode(&wire).unwrap(), Frame::Message(line(i)));
            inbox.arrived(wire.len(), t);
        }
        if i == 4 {
            assert!(out.ack(inbox.ack()));
        }
    }
    // Another socket: fresh streams, and the receiver says it has six.
    let (mut a, mut b) = (Codec::new(true, 1 << 20), Codec::new(true, 1 << 20));
    let has = inbox.received();
    assert!(out.can_follow(has));
    assert!(out.ack(has));
    for n in has + 1..=out.sent() {
        let wire = a.encode(out.get(n).unwrap());
        assert_eq!(b.decode(&wire).unwrap(), Frame::Message(line(n as u32)));
        inbox.arrived(wire.len(), t);
    }
    assert_eq!(inbox.received(), 10);
}

#[test]
fn headers() {
    assert_eq!(offer(), VERSION.to_string());
    assert_eq!(parse(&offer()), Some(""));
    assert_eq!(parse(&with("tok3n")), Some("tok3n"));
    assert_eq!(parse(&with(42)), Some("42"));
    assert_eq!(parse(" 1  7 "), Some("7"));
    assert_eq!(parse("2 x"), None);
    assert_eq!(parse("x"), None);
    assert_eq!(parse(""), None);
}
