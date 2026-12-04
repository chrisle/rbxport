//! A lost output is reopened, once, with the player's settings (#773).
//!
//! The sink is a `NullSink` that a test can tell to report itself lost, which
//! is what the device stream does after a route or rate change.

#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use rbl_deck::{NullSink, Sink, StreamWish};
use rbxport_lib::dto::LimiterDto;
use rbxport_lib::player::Player;
use tauri::{Listener, Manager};

type Opened = Arc<Mutex<Vec<(Arc<NullSink>, Option<String>)>>>;

fn player() -> (Player, Opened) {
    let opened: Opened = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&opened);
    let player = Player::with_sink(Box::new(move |render, device, _wish: StreamWish| {
        let sink = Arc::new(NullSink::new(44_100, render));
        log.lock().unwrap().push((Arc::clone(&sink), device));
        Ok(sink as Arc<dyn Sink>)
    }));
    (player, opened)
}

fn opens(opened: &Opened) -> usize {
    opened.lock().unwrap().len()
}

fn lose_latest(opened: &Opened) {
    opened.lock().unwrap().last().unwrap().0.lose();
}

#[test]
fn a_lost_output_is_rebuilt_once_with_the_settings_and_the_interface_is_told() {
    let (player, opened) = player();
    let app = tauri::test::mock_app();
    let resets = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&resets);
    app.listen("deck:reset", move |_| *seen.lock().unwrap() += 1);

    player.set_device(Some("airpods".to_owned()));
    player.set_master_level(1.5);
    let limiter = player.set_limiter(LimiterDto { input_gain_db: 3.0, enabled: true, ceiling_db: -2.0, release_ms: 200.0 });
    let first = player.engine(app.handle()).unwrap();
    assert_eq!(opens(&opened), 1);
    // The engine is playing when the route goes.
    opened.lock().unwrap()[0].0.start().unwrap();
    lose_latest(&opened);

    let second = player.engine(app.handle()).unwrap();
    assert_eq!(opens(&opened), 2, "a lost output is reopened");
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(opened.lock().unwrap()[1].1.as_deref(), Some("airpods"), "on the chosen device");
    assert!((second.master().gain() - player.master_level()).abs() < f32::EPSILON);
    assert!(player.master_level() > 1.2, "a raised master level survives");
    assert!(second.limiter().enabled());
    assert_eq!(second.limiter().ceiling_db(), limiter.ceiling_db);
    assert!(Arc::ptr_eq(&player.opened().unwrap(), &second), "the player holds the new engine");

    // Healthy again: asking again does not rebuild.
    let third = player.engine(app.handle()).unwrap();
    assert!(Arc::ptr_eq(&second, &third));
    assert_eq!(opens(&opened), 2);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(*resets.lock().unwrap(), 1, "deck:reset once, as a device change does");
}

#[test]
fn a_healthy_output_is_never_rebuilt() {
    // An underrun (Xrun) is not recorded as a loss, so the sink stays healthy.
    let (player, opened) = player();
    let app = tauri::test::mock_app();
    let first = player.engine(app.handle()).unwrap();
    for _ in 0..5 {
        assert!(Arc::ptr_eq(&first, &player.engine(app.handle()).unwrap()));
    }
    assert_eq!(opens(&opened), 1);
}

#[test]
fn an_output_lost_again_at_once_does_not_loop() {
    let (player, opened) = player();
    let app = tauri::test::mock_app();
    player.engine(app.handle()).unwrap();
    lose_latest(&opened);
    player.engine(app.handle()).unwrap();
    assert_eq!(opens(&opened), 2);
    // The new device reports lost straight away.
    lose_latest(&opened);
    for _ in 0..10 {
        player.engine(app.handle()).unwrap();
    }
    assert_eq!(opens(&opened), 2, "inside the backoff the held engine is kept");
}

#[test]
fn a_failed_reopen_is_an_error_not_a_panic() {
    let calls = Arc::new(Mutex::new(0_u32));
    let count = Arc::clone(&calls);
    let first: Arc<Mutex<Option<Arc<NullSink>>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&first);
    let player = Player::with_sink(Box::new(move |render, _, _| {
        let mut n = count.lock().unwrap();
        *n += 1;
        if *n > 1 {
            return Err(rbl_deck::DeckError::NoDevice);
        }
        let sink = Arc::new(NullSink::new(44_100, render));
        *slot.lock().unwrap() = Some(Arc::clone(&sink));
        Ok(sink as Arc<dyn Sink>)
    }));
    let app = tauri::test::mock_app();
    player.engine(app.handle()).unwrap();
    first.lock().unwrap().as_ref().unwrap().lose();
    assert!(player.engine(app.handle()).is_err());
    assert!(player.opened().is_none(), "no engine stays bound to the dead sink");
}
