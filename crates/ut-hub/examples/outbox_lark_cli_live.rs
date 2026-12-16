//! 待真机：check the owner's `lark-cli` login on the hub and dry-run one send (nothing is delivered).
//!
//! Never run in CI. Run on the hub account only, after stopping nothing (dry-run does not touch the app's
//! long connection):
//!
//! ```text
//! UT_LARK_HOME=<lark-cli home> UT_DRY_CHAT=<chat id> cargo run -p ut-hub --example outbox_lark_cli_live
//! ```
//!
//! Prints only statuses; the chat id and every token stay out of the output (redacted).

use std::time::Duration;

use ut_hub::feishu::redact::Redactor;
use ut_hub::outbox::lark_cli::{LarkCli, LarkCliConfig};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let home = std::env::var_os("UT_LARK_HOME").expect("UT_LARK_HOME");
    let chat = std::env::var("UT_DRY_CHAT").expect("UT_DRY_CHAT");
    let cli = LarkCli::new(
        LarkCliConfig {
            bin: "lark-cli".into(),
            home: home.into(),
            timeout: Duration::from_secs(30),
        },
        Redactor::new([chat.clone()]),
    );
    println!("user auth (no verify): {:?}", cli.user_auth(false).await);
    println!("user auth (verify):    {:?}", cli.user_auth(true).await);
    let r = cli
        .run(
            &[
                "im",
                "+messages-send",
                "--chat-id",
                &chat,
                "--as",
                "user",
                "--markdown",
                "-",
                "--dry-run",
                "--json",
            ],
            Some("UT outbox dry-run"),
        )
        .await;
    println!("dry-run send: {}", if r.is_ok() { "ok" } else { "failed" });
}
