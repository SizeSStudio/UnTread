//! CardKit streamer: throttle and coalescing under a paused clock, strictly increasing sequences,
//! backoff on every failure and its recovery, retries running out, the final text's deadline and
//! whole-card fallback, and closing on finish and on drop.

use std::sync::Mutex;

use tokio::time::Instant;

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Create(Value),
    Send(CardTarget, String),
    Update {
        content: String,
        seq: u64,
        at: Duration,
    },
    Close {
        seq: u64,
    },
    Replace {
        seq: u64,
        card: Value,
    },
}

/// Records every call with its (paused-clock) time; the first `limit` updates answer "rate limited",
/// the next `errors` fail otherwise, and updates whose text is in `refuse` always fail.
struct Recorder {
    t0: Instant,
    calls: Mutex<Vec<Call>>,
    limit: Mutex<u32>,
    errors: Mutex<u32>,
    refuse: Mutex<Vec<String>>,
    /// Updates with this text never answer (a hung request).
    hang: Mutex<Vec<String>>,
    /// The card was deleted: every update answers "gone".
    gone: Mutex<bool>,
}

impl Recorder {
    fn new(limit: u32) -> Arc<Self> {
        Self::with(limit, 0, &[])
    }
    fn with(limit: u32, errors: u32, refuse: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            t0: Instant::now(),
            calls: Mutex::new(vec![]),
            limit: Mutex::new(limit),
            errors: Mutex::new(errors),
            refuse: Mutex::new(refuse.iter().map(|s| (*s).to_owned()).collect()),
            hang: Mutex::new(vec![]),
            gone: Mutex::new(false),
        })
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn updates(&self) -> Vec<(String, u64, Duration)> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::Update { content, seq, at } => Some((content, seq, at)),
                _ => None,
            })
            .collect()
    }
}

impl CardKitApi for Recorder {
    fn create_card<'a>(&'a self, card: &'a Value) -> BoxFut<'a, Result<String, ApiCallError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(Call::Create(card.clone()));
            Ok("card_fake_1".into())
        })
    }
    fn send_card<'a>(
        &'a self,
        target: &'a CardTarget,
        card_id: &'a str,
    ) -> BoxFut<'a, Result<String, ApiCallError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(Call::Send(target.clone(), card_id.into()));
            Ok("om_fake_card_msg".into())
        })
    }
    fn update_text<'a>(
        &'a self,
        _card_id: &'a str,
        element_id: &'a str,
        content: &'a str,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            assert_eq!(element_id, STREAM_ELEMENT);
            self.calls.lock().unwrap().push(Call::Update {
                content: content.into(),
                seq: sequence,
                at: self.t0.elapsed(),
            });
            if self.hang.lock().unwrap().iter().any(|h| h == content) {
                std::future::pending::<()>().await;
            }
            if *self.gone.lock().unwrap() {
                return Err(ApiCallError::Code {
                    http: 400,
                    code: 230_011,
                    msg: "message recalled".into(),
                });
            }
            let mut l = self.limit.lock().unwrap();
            if *l > 0 {
                *l -= 1;
                return Err(ApiCallError::Code {
                    http: 200,
                    code: 99_991_400,
                    msg: "request trigger frequency limit".into(),
                });
            }
            let mut e = self.errors.lock().unwrap();
            if *e > 0 || self.refuse.lock().unwrap().iter().any(|r| r == content) {
                *e = e.saturating_sub(1);
                return Err(ApiCallError::Uncertain("http 502".into()));
            }
            Ok(())
        })
    }
    fn close_streaming<'a>(
        &'a self,
        _card_id: &'a str,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(Call::Close { seq: sequence });
            Ok(())
        })
    }
    fn replace_card<'a>(
        &'a self,
        _card_id: &'a str,
        card: &'a Value,
        sequence: u64,
    ) -> BoxFut<'a, Result<(), ApiCallError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(Call::Replace {
                seq: sequence,
                card: card.clone(),
            });
            Ok(())
        })
    }
}

fn seqs_strictly_increase(calls: &[Call]) -> bool {
    let seqs: Vec<u64> = calls
        .iter()
        .filter_map(|c| match c {
            Call::Update { seq, .. } | Call::Close { seq } | Call::Replace { seq, .. } => {
                Some(*seq)
            }
            _ => None,
        })
        .collect();
    seqs.windows(2).all(|w| w[0] < w[1])
}

#[tokio::test(start_paused = true)]
async fn open_creates_a_streaming_card_and_sends_it() {
    let api = Recorder::new(0);
    let target = CardTarget::Reply {
        message_id: "om_fake_q".into(),
    };
    let w = StreamWriter::open(
        api.clone(),
        &target,
        Some("回答"),
        "",
        StreamConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(w.card_id, "card_fake_1");
    assert_eq!(w.message_id, "om_fake_card_msg");
    let calls = api.calls();
    let Call::Create(card) = &calls[0] else {
        panic!("{calls:?}")
    };
    assert_eq!(card["schema"], "2.0");
    assert_eq!(card["config"]["streaming_mode"], true);
    assert_eq!(card["body"]["elements"][0]["element_id"], STREAM_ELEMENT);
    assert_eq!(calls[1], Call::Send(target, "card_fake_1".into()));
    let stats = w.finish("好了").await;
    assert!(stats.closed);
}

#[tokio::test(start_paused = true)]
async fn rapid_pushes_are_coalesced_to_one_update_per_interval() {
    let api = Recorder::new(0);
    let cfg = StreamConfig::default();
    let w = StreamWriter::start(
        api.clone(),
        "card_fake_1".into(),
        "om_x".into(),
        cfg.clone(),
    );
    let mut text = String::new();
    // 50 tokens over 500 ms: far faster than the 100 ms interval.
    for i in 0..50 {
        text.push_str(&format!("t{i} "));
        w.push(text.clone());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let stats = w.finish(format!("{text}END")).await;
    let ups = api.updates();
    assert!(ups.len() <= 8, "too many updates: {}", ups.len());
    assert!(ups.len() >= 5, "too few updates: {}", ups.len());
    for w in ups.windows(2) {
        assert!(
            w[1].2 - w[0].2 >= cfg.min_interval,
            "interval broken: {ups:?}"
        );
    }
    // Newest text wins: every update is a later text than the previous one, and the last is the final.
    for w in ups.windows(2) {
        assert!(w[1].0.len() > w[0].0.len());
    }
    assert!(ups.last().unwrap().0.ends_with("END"));
    let calls = api.calls();
    assert!(matches!(calls.last(), Some(Call::Close { .. })));
    assert!(seqs_strictly_increase(&calls));
    assert!(stats.closed);
    assert_eq!(stats.rate_limited, 0);
    assert!(stats.coalesced >= 40, "{stats:?}");
}

#[tokio::test(start_paused = true)]
async fn rate_limit_doubles_the_interval_and_retries_the_same_text() {
    let api = Recorder::new(2);
    let cfg = StreamConfig {
        min_interval: Duration::from_millis(300),
        ..StreamConfig::default()
    };
    let w = StreamWriter::start(api.clone(), "card_fake_1".into(), "om_x".into(), cfg);
    w.push("一");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let stats = w.finish("一二").await;
    let ups = api.updates();
    // Tries: "一" limited at 0, retry at +600 limited, retry at +1200 ok (interval steps back to 600);
    // then the final 600 later.
    assert_eq!(
        ups.iter().map(|u| u.0.as_str()).collect::<Vec<_>>(),
        ["一", "一", "一", "一二"]
    );
    assert_eq!(ups[1].2 - ups[0].2, Duration::from_millis(600));
    assert_eq!(ups[2].2 - ups[1].2, Duration::from_millis(1200));
    assert_eq!(ups[3].2 - ups[2].2, Duration::from_millis(600));
    assert_eq!(stats.rate_limited, 2);
    assert_eq!(stats.updates, 2);
    assert!(stats.final_delivered && !stats.final_by_replace);
    assert!(seqs_strictly_increase(&api.calls()));
}

#[tokio::test(start_paused = true)]
async fn other_errors_back_off_too_and_the_pace_recovers() {
    let api = Recorder::with(0, 2, &[]);
    let cfg = StreamConfig {
        min_interval: Duration::from_millis(100),
        ..StreamConfig::default()
    };
    let w = StreamWriter::start(api.clone(), "card_fake_1".into(), "om_x".into(), cfg);
    w.push("a");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let stats = w.finish("ab").await;
    let ups = api.updates();
    let gaps: Vec<u128> = ups
        .windows(2)
        .map(|w| (w[1].2 - w[0].2).as_millis())
        .collect();
    // Failed at 0 and +200 (interval 100 → 200 → 400), ok at +400 more; then back to 200 for the final.
    assert_eq!(gaps, [200, 400, 200], "{ups:?}");
    assert_eq!((stats.errors, stats.rate_limited), (2, 0));
    assert!(stats.final_delivered);
}

#[tokio::test(start_paused = true)]
async fn an_update_that_runs_out_of_retries_is_dropped_but_later_text_goes_out() {
    let api = Recorder::with(0, 0, &["stuck"]);
    let cfg = StreamConfig {
        max_retries: 2,
        ..StreamConfig::default()
    };
    let w = StreamWriter::start(api.clone(), "card_fake_1".into(), "om_x".into(), cfg);
    w.push("stuck");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let stats = w.finish("done").await;
    let ups = api.updates();
    assert_eq!(ups.iter().filter(|u| u.0 == "stuck").count(), 3);
    assert_eq!(ups.last().unwrap().0, "done");
    assert_eq!(stats.dropped, 1);
    assert!(stats.final_delivered && stats.closed);
}

#[tokio::test(start_paused = true)]
async fn a_final_text_that_will_not_land_replaces_the_whole_card() {
    let api = Recorder::with(0, 0, &["FINAL"]);
    let cfg = StreamConfig {
        final_deadline: Duration::from_secs(5),
        ..StreamConfig::default()
    };
    let w = StreamWriter::start_titled(
        api.clone(),
        "card_fake_1".into(),
        "om_x".into(),
        Some("回答".into()),
        cfg,
    );
    w.push("half");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let t0 = Instant::now();
    let stats = w.finish("FINAL").await;
    // Retried well past max_retries, until the deadline.
    let finals = api.updates().iter().filter(|u| u.0 == "FINAL").count();
    assert!(finals > 4, "{finals}");
    assert!(t0.elapsed() <= Duration::from_secs(6));
    let calls = api.calls();
    let Some(Call::Replace { card, .. }) = calls.last() else {
        panic!("{calls:?}")
    };
    assert_eq!(card["body"]["elements"][0]["content"], "FINAL");
    assert_eq!(card["config"]["streaming_mode"], false);
    assert_eq!(card["header"]["title"]["content"], "回答");
    assert!(stats.final_delivered && stats.final_by_replace && stats.closed);
    assert!(seqs_strictly_increase(&calls));
}

/// Round 3 #14: a final-text call that never answers no longer holds the card past the deadline.
#[tokio::test(start_paused = true)]
async fn a_hung_final_text_call_still_falls_back_by_the_deadline() {
    let api = Recorder::new(0);
    api.hang.lock().unwrap().push("FINAL".into());
    let cfg = StreamConfig {
        final_deadline: Duration::from_secs(3),
        ..StreamConfig::default()
    };
    let w = StreamWriter::start_titled(
        api.clone(),
        "card_fake_1".into(),
        "om_x".into(),
        Some("回答".into()),
        cfg,
    );
    w.push("half");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let t0 = Instant::now();
    let stats = w.finish("FINAL").await;
    assert!(t0.elapsed() <= Duration::from_secs(4), "{:?}", t0.elapsed());
    assert!(stats.final_delivered && stats.final_by_replace && stats.closed);
    assert!(matches!(api.calls().last(), Some(Call::Replace { .. })));
}

#[tokio::test(start_paused = true)]
async fn dropping_the_writer_without_finish_still_closes_streaming() {
    let api = Recorder::new(0);
    let w = StreamWriter::start(
        api.clone(),
        "card_fake_1".into(),
        "om_x".into(),
        StreamConfig::default(),
    );
    w.push("partial");
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(w);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let calls = api.calls();
    assert!(
        matches!(calls.last(), Some(Call::Close { .. })),
        "{calls:?}"
    );
}

#[test]
fn rate_limit_classification() {
    assert!(is_rate_limited(&ApiCallError::Code {
        http: 429,
        code: 0,
        msg: String::new()
    }));
    assert!(is_rate_limited(&ApiCallError::Code {
        http: 200,
        code: 230_020,
        msg: String::new()
    }));
    assert!(!is_rate_limited(&ApiCallError::Code {
        http: 200,
        code: 230_001,
        msg: String::new()
    }));
    assert!(!is_rate_limited(&ApiCallError::NotSent("x".into())));
}

#[test]
fn config_file_overrides_defaults() {
    let f: StreamConfigFile = serde_yaml_ng::from_str("min_interval_ms: 300").unwrap();
    let c = StreamConfig::from(f);
    assert_eq!(c.min_interval, Duration::from_millis(300));
    assert_eq!(c.max_interval, StreamConfig::default().max_interval);
    let c = StreamConfig::from(StreamConfigFile::default());
    assert_eq!(c, StreamConfig::default());
    assert!(serde_yaml_ng::from_str::<StreamConfigFile>("min_interval: 3").is_err());
}

/// Carbon FU-2: the owner deleted the streaming card: the writer stops at the first "gone" answer instead
/// of retrying for the whole final deadline, and makes no replace or close calls for it.
#[tokio::test(start_paused = true)]
async fn a_deleted_card_stops_the_stream_at_once() {
    let api = Recorder::new(0);
    *api.gone.lock().unwrap() = true;
    let w = StreamWriter::start_titled(
        api.clone(),
        "card_fake_1".into(),
        "om_x".into(),
        None,
        StreamConfig::default(),
    );
    w.push("half");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let t0 = Instant::now();
    let stats = w.finish("FINAL").await;
    assert!(t0.elapsed() < Duration::from_secs(1));
    let calls = api.calls();
    assert_eq!(api.updates().len(), 1, "{calls:?}");
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, Call::Replace { .. } | Call::Close { .. })),
        "{calls:?}"
    );
    assert!(!stats.final_delivered);
}
