//! Parked listeners: the socket of a listener stays open while no hub listens on it, so a client that connects then
//! waits and is admitted by the hub that takes the listener next.

use sdrkit_core::net::{Conn, FakeTransport, Transport};
use sdrkit_serve_core::{
    Block, Config, ConnOutlet, Context, Hub, Listen, Parser, Protocol, RefuseAll, SampleType,
    Session,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The source's bytes as they are, no greeting, commands ignored.
struct Raw;

struct Ignore;

impl Parser for Ignore {
    fn feed(&mut self, _bytes: &[u8], _cx: &mut Context<'_>) {}
}

impl Protocol for Raw {
    fn name(&self) -> &'static str {
        "raw"
    }
    fn session(&self, conn: &dyn Conn, source: SampleType) -> Session {
        Session {
            greeting: Vec::new(),
            outlet: Some(Box::new(ConnOutlet::new(conn.try_clone().unwrap(), source))),
            parser: Box::new(Ignore),
        }
    }
}

fn hub() -> Hub {
    let first = Block {
        format: SampleType::Cu8,
        centre_hz: 100e6,
        rate_hz: 2.4e6,
        lost: 0,
    };
    Hub::new(Config::default(), &first).unwrap().0
}

/// Waits until `hub` has `n` clients.
fn clients(hub: &Hub, n: usize) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        if hub.snapshot().clients.iter().filter(|c| !c.closed).count() == n {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn a_client_that_connects_to_a_parked_listener_is_admitted_by_the_next_hub() {
    let net: Arc<dyn Transport> = Arc::new(FakeTransport::new());
    let old = hub();
    let listen = Listen {
        host: "127.0.0.1".into(),
        port: 0,
        allow: Vec::new(),
    };
    let l = old
        .listen(&net, &listen, Arc::new(Raw), Arc::new(RefuseAll))
        .unwrap();
    let mut parked = old.park();
    assert_eq!(parked.len(), 1);
    assert_eq!(parked[0].id(), l.id);
    // Nobody listens now: the connection waits in the socket.
    let _c = net
        .connect("127.0.0.1", l.addr.port(), false, Duration::from_secs(2))
        .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(clients(&old, 0));
    drop(old);
    let new = hub();
    let again = new
        .resume(
            parked.remove(0),
            Vec::new(),
            Arc::new(Raw),
            Arc::new(RefuseAll),
        )
        .unwrap();
    assert_eq!(again.addr, l.addr);
    assert!(clients(&new, 1), "the waiting client was not admitted");
}

#[test]
fn a_listener_that_goes_on_in_its_hub_keeps_its_id() {
    let net: Arc<dyn Transport> = Arc::new(FakeTransport::new());
    let hub = hub();
    let listen = Listen {
        host: "127.0.0.1".into(),
        port: 0,
        allow: Vec::new(),
    };
    let l = hub
        .listen(&net, &listen, Arc::new(Raw), Arc::new(RefuseAll))
        .unwrap();
    let mut parked = hub.park();
    assert!(hub.snapshot().listeners.is_empty());
    let again = hub
        .resume(
            parked.remove(0),
            Vec::new(),
            Arc::new(Raw),
            Arc::new(RefuseAll),
        )
        .unwrap();
    assert_eq!(again, l);
    let _c = net
        .connect("127.0.0.1", l.addr.port(), false, Duration::from_secs(2))
        .unwrap();
    assert!(clients(&hub, 1));
    assert_eq!(hub.snapshot().clients[0].listener, l.id);
}
