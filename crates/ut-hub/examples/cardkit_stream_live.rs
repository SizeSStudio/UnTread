//! 待真机：stream one CardKit card through `StreamWriter` against the real app, to confirm the throttle
//! defaults on production (P3 measured 300 / 100 ms gaps with no rate limiting using raw calls).
//!
//! Never run in CI, and only in a window where the TS hub is stopped (one app, one long connection — this
//! example uses OpenAPI only, but the same window rule keeps the test messages out of the live triage).
//!
//! ```text
//! UT_FEISHU_APP_ID=… UT_FEISHU_APP_SECRET=… UT_STREAM_TO=<owner open_id> \
//!   cargo run -p ut-hub --example cardkit_stream_live
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use ut_hub::feishu::cardkit::{CardTarget, StreamConfig, StreamWriter};
use ut_hub::feishu::{OpenApi, SecretString};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let app_id = std::env::var("UT_FEISHU_APP_ID").expect("UT_FEISHU_APP_ID");
    let secret =
        SecretString::new(std::env::var("UT_FEISHU_APP_SECRET").expect("UT_FEISHU_APP_SECRET"));
    let to = std::env::var("UT_STREAM_TO").expect("UT_STREAM_TO");
    let api = OpenApi::new(None, app_id, secret, Duration::from_secs(10)).expect("client");
    for gap_ms in [100u64, 50] {
        let cfg = StreamConfig {
            min_interval: Duration::from_millis(gap_ms),
            ..StreamConfig::default()
        };
        let t0 = Instant::now();
        let w = StreamWriter::open(
            Arc::new(api.clone()),
            &CardTarget::User {
                open_id: to.clone(),
            },
            Some("UT 流式测试"),
            "",
            cfg,
        )
        .await
        .expect("open");
        let mut text = String::new();
        for i in 0..80 {
            text.push_str(&format!("{i} "));
            w.push(text.clone());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let stats = w.finish(format!("{text}\n\n完成")).await;
        println!(
            "min_interval={gap_ms} ms total={} ms {stats:?}",
            t0.elapsed().as_millis()
        );
    }
}
