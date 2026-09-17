//! Replay test against a recorded-format WebSocket capture.
//!
//! IMPORTANT: `fixtures/synthetic_market_capture.json` is a SYNTHETIC
//! fixture handcrafted to match the documented wire format (see
//! docs/polymarket-api-notes.md), not an actual recording from
//! Polymarket's production feed - this project made no live WS connection
//! to Polymarket. It replays through the real parsing/conversion/book-
//! application code paths (`spreadforge_feed::wire`, `convert`,
//! `parse_message_envelope`, `apply_book_event`), not a reimplementation,
//! so it does exercise the production logic end-to-end. A true replay
//! against a real recorded capture should be substituted here once one
//! exists.
//!
//! This also serves as the project's "sequence gap" fault-injection test:
//! the fixture's final message is a price_change for a token that was
//! never snapshotted, modeling exactly the situation Polymarket's feed
//! can produce (no exchange sequence number - see
//! docs/polymarket-api-notes.md) that requires a REST resync.

use spreadforge_book::{ApplyOutcome, BookStore};
use spreadforge_common::{FeedTimestamp, TokenId};
use spreadforge_feed::wire::MarketEvent;
use spreadforge_feed::{apply_book_event, convert, parse_message_envelope};

const CAPTURE: &str = include_str!("fixtures/synthetic_market_capture.json");

#[test]
fn replays_a_recorded_format_capture_and_reconstructs_book_state() {
    let events = parse_message_envelope(CAPTURE);
    assert_eq!(
        events.len(),
        7,
        "fixture should parse into exactly 7 events"
    );

    let mut store = BookStore::new();
    let mut unknown_token_events = 0usize;

    for event in events {
        let received_at = FeedTimestamp::now();
        match event {
            MarketEvent::Book(b) => {
                apply_book_event(&mut store, &b, received_at)
                    .expect("valid synthetic book event must apply cleanly");
            }
            MarketEvent::PriceChange(p) => {
                for item in p.price_changes {
                    let token_id = TokenId::from(item.asset_id.clone());
                    let (price, size, side) = (
                        convert::parse_price(&item.price).unwrap(),
                        convert::parse_size(&item.size).unwrap(),
                        convert::parse_book_side(&item.side).unwrap(),
                    );
                    let outcome = store.apply_level_update(
                        &token_id,
                        side,
                        price,
                        size,
                        item.hash.clone(),
                        received_at,
                    );
                    if outcome == ApplyOutcome::UnknownToken {
                        unknown_token_events += 1;
                    }
                }
            }
            // last_trade_price / tick_size_change don't mutate book state
            // in this project (see ws.rs) - just confirm they parsed.
            MarketEvent::LastTradePrice(_)
            | MarketEvent::TickSizeChange(_)
            | MarketEvent::Unknown => {}
        }
    }

    // Two book snapshots bootstrapped both tokens.
    assert!(store.contains(&TokenId::from("111100")));
    assert!(store.contains(&TokenId::from("111101")));

    let yes = store.get(&TokenId::from("111100")).unwrap();
    // Snapshot best ask was 0.45; the first price_change removed it
    // (size=0), the second added a new, better 0.44 level - best ask must
    // reflect the latest state, not the original snapshot.
    let (best_ask_price, best_ask_size) = yes
        .best_ask()
        .expect("yes token must still have an ask side");
    assert_eq!(best_ask_price.raw().to_string(), "0.44");
    assert_eq!(best_ask_size.raw().to_string(), "60");

    // Local sequence counter advanced with every applied message for this
    // token (1 snapshot + 2 price_change deltas = 3) - this is the
    // project's locally-assigned "sequence number" substitute, since
    // Polymarket's feed doesn't expose a real one.
    assert_eq!(yes.local_seq, 3);

    let no = store.get(&TokenId::from("111101")).unwrap();
    assert_eq!(no.local_seq, 1); // only the initial snapshot touched this token

    // The final fixture message references a token (999999) that was
    // never snapshotted - exactly the "gap" scenario that forces a REST
    // resync rather than trusting an exchange sequence number.
    assert_eq!(
        unknown_token_events, 1,
        "the unseen-token price_change must surface as a gap requiring resync"
    );
    assert!(!store.contains(&TokenId::from("999999")));
}
