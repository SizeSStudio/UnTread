//! CardKit streamer: throttle and coalescing under a paused clock, strictly increasing sequences,
//! rate-limit backoff, and the close call.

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
}

/// Records every call with its (paused-clock) time; the first `limit` updates answer "rate limited".
struct Recorder {
    t0: Instant,
    calls: Mutex<Vec<Call>>,
    limit: Mutex<u32>,
}

impl Recorder {
    fn new(limit: u32) -> Arc<Self> {
        Arc::new(Self {
            t0: Instant::now(),
            calls: Mutex::new(vec![]),
            limit: Mutex::new(limit),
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
            let mut l = self.limit.lock().unwrap();
            if *l > 0 {
                *l -= 1;
                return Err(ApiCallError::Code {
                    http: 200,
                    code: 99_991_400,
                    msg: "request trigger frequency limit".into(),
                });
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
}

fn seqs_strictly_increase(calls: &[Call]) -> bool {
    let seqs: Vec<u64> = calls
        .iter()
        .filter_map(|c| match c {
            Call::Update { seq, .. } | Call::Close { seq } => Some(*seq),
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
    // Tries: "一" limited at 0, retry at +600 limited, retry at +1200 ok; then the final at +2400.
    assert_eq!(
        ups.iter().map(|u| u.0.as_str()).collect::<Vec<_>>(),
        ["一", "一", "一", "一二"]
    );
    assert_eq!(ups[1].2 - ups[0].2, Duration::from_millis(600));
    assert_eq!(ups[2].2 - ups[1].2, Duration::from_millis(1200));
    assert_eq!(ups[3].2 - ups[2].2, Duration::from_millis(1200));
    assert_eq!(stats.rate_limited, 2);
    assert_eq!(stats.updates, 2);
    assert!(seqs_strictly_increase(&api.calls()));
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
