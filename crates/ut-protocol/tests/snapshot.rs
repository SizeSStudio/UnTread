//! `/api/v1`、`/node/v1` 与配置文件 schema 只加不减（12 §7）。
//!
//! - 有窄化：失败，列出每一处。
//! - 只有加法：失败，提示 `UT_SNAPSHOT=update cargo test -p ut-protocol` 把加法写进基线。
//! - 没有基线：同样要 `UT_SNAPSHOT=update` 才会生成，防止 CI 上悄悄重建。

use std::path::PathBuf;

use ut_protocol::api::project::ProjectFile;
use ut_protocol::api::roles::RolesFile;
use ut_protocol::api::snapshot::{config_schema, narrowings, snapshot};

fn update() -> bool {
    std::env::var("UT_SNAPSHOT").as_deref() == Ok("update")
}

fn pretty(v: &serde_json::Value) -> String {
    let mut s = serde_json::to_string_pretty(v).expect("schema 可序列化");
    s.push('\n');
    s
}

/// 把 `current` 和磁盘上的基线比；`widen_only` 时窄化一律失败。
fn compare(path: PathBuf, current: &serde_json::Value, widen_only: bool) {
    let text = pretty(current);
    let Ok(old_text) = std::fs::read_to_string(&path) else {
        assert!(
            update(),
            "{} 不存在；用 UT_SNAPSHOT=update 生成",
            path.display()
        );
        std::fs::write(&path, text).expect("写基线");
        return;
    };
    if old_text == text {
        return;
    }
    let old: serde_json::Value = serde_json::from_str(&old_text).expect("基线是 JSON");
    if widen_only {
        let errs = narrowings(&old, current);
        assert!(
            errs.is_empty(),
            "协议被窄化（只许加不许减）：\n  {}",
            errs.join("\n  ")
        );
    }
    assert!(
        update(),
        "{} 有加法未记入基线；确认是有意的加法后用 UT_SNAPSHOT=update cargo test -p ut-protocol 更新",
        path.display()
    );
    std::fs::write(&path, text).expect("写基线");
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn wire_snapshot_only_widens() {
    compare(crate_dir().join("snapshot.json"), &snapshot(), true);
}

#[test]
fn config_schemas_match_docs() {
    let docs = crate_dir().join("../../docs/tech/v030");
    compare(
        docs.join("roles.schema.json"),
        &config_schema::<RolesFile>(),
        true,
    );
    compare(
        docs.join("ut-project.schema.json"),
        &config_schema::<ProjectFile>(),
        true,
    );
}

/// 检查器对真实快照不误报：同一份和自己比必须为空（`compare` 文本相同时会跳过检查器，这里补上）。
#[test]
fn checker_has_no_false_positives_on_real_schemas() {
    for v in [
        snapshot(),
        config_schema::<RolesFile>(),
        config_schema::<ProjectFile>(),
    ] {
        let errs = narrowings(&v, &v);
        assert!(errs.is_empty(), "误报：\n  {}", errs.join("\n  "));
    }
}

/// 在真实快照上造一个旧基线（把 `PairRequest.role` 加回去），检查器要报出「字段被删除」。
#[test]
fn checker_flags_real_narrowing() {
    let mut old = snapshot();
    let pair = old["$defs"]["PairRequest"]
        .as_object_mut()
        .expect("PairRequest");
    pair["properties"]
        .as_object_mut()
        .expect("properties")
        .insert(
            "role".into(),
            serde_json::json!({ "$ref": "#/$defs/DeviceRole" }),
        );
    let errs = narrowings(&old, &snapshot());
    assert!(
        errs.iter()
            .any(|e| e.contains("PairRequest") && e.contains("role")),
        "{errs:?}"
    );
}
