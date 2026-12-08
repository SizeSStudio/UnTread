//! 样例文件能解析、帧能往返、口令不进 Debug。

use std::path::PathBuf;

use ut_protocol::api::project::{OutboundSpec, ProjectFile};
use ut_protocol::api::roles::RolesFile;
use ut_protocol::api::types::*;
use ut_protocol::api::{ClientFrame, Command, Decision, HubFrame, Reply, WriteAck, WriteResult};
use ut_protocol::node::{AgentEvent, AgentEventFrame, Fence, NodeFrame};

fn docs(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/tech/v030")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("读 {}: {e}", p.display()))
}

#[test]
fn roles_example_parses() {
    let f: RolesFile =
        serde_yaml_ng::from_str(&docs("roles.example.yaml")).expect("roles.example.yaml");
    assert_eq!(f.version, 1);
    assert!(f.roles.contains_key(&RoleName::Main));
}

#[test]
fn project_example_parses() {
    let f: ProjectFile =
        serde_yaml_ng::from_str(&docs("ut-project.example.yaml")).expect("ut-project.example.yaml");
    assert!(!f.sources.is_empty() && !f.actions.is_empty() && !f.outbound.is_empty());
    // 机器人渠道没写 confirm 时默认先确认。
    assert!(
        f.outbound
            .iter()
            .any(|o| matches!(o, OutboundSpec::Bot { confirm: true, .. }))
    );
}

#[test]
fn owner_outbound_cannot_disable_confirm() {
    let yaml = "version: 1\nname: x\noutbound:\n  - as: owner\n    id: o\n    confirm: false\n    channel: { kind: feishu_dm, person: someone }\n";
    assert!(serde_yaml_ng::from_str::<ProjectFile>(yaml).is_err());
}

#[test]
fn unknown_config_field_is_rejected() {
    assert!(serde_yaml_ng::from_str::<RolesFile>("version: 1\nroles: {}\ntier: chat\n").is_err());
}

#[test]
fn write_frame_roundtrips_and_requires_client_op_id() {
    let frame = ClientFrame::Write {
        id: 7,
        client_op_id: ClientOpId::from("op-1"),
        command: Command::ApprovalDecide {
            approval: ApprovalId::from("ap_1"),
            draft_version: 2,
            decision: Decision::Reject {
                reason: Some("改天".into()),
            },
        },
    };
    let json = serde_json::to_value(&frame).unwrap();
    assert_eq!(json["t"], "write");
    assert_eq!(json["command"]["cmd"], "approval_decide");
    assert_eq!(
        serde_json::from_value::<ClientFrame>(json.clone()).unwrap(),
        frame
    );

    let mut missing = json;
    missing.as_object_mut().unwrap().remove("client_op_id");
    assert!(serde_json::from_value::<ClientFrame>(missing).is_err());
}

#[test]
fn hub_reply_roundtrips() {
    let frame = HubFrame::Reply {
        id: 7,
        reply: Box::new(Reply::Written(WriteAck {
            seq: 42,
            result: WriteResult::Done,
        })),
    };
    let s = serde_json::to_string(&frame).unwrap();
    assert_eq!(serde_json::from_str::<HubFrame>(&s).unwrap(), frame);
}

#[test]
fn node_event_roundtrips() {
    let frame = NodeFrame::Event(AgentEventFrame {
        fence: Fence {
            lane: LaneId::from("console:main"),
            run: RunId::from("r_1"),
            attempt: 3,
            epoch: Some(9),
        },
        seq: 1,
        ts: 0,
        event: AgentEvent::Error {
            class: ErrorClass::NoCapacity,
            fingerprint: "agy:capacity".into(),
            message: "no capacity".into(),
            retry_at: None,
        },
    });
    let s = serde_json::to_string(&frame).unwrap();
    assert_eq!(serde_json::from_str::<NodeFrame>(&s).unwrap(), frame);
}

#[test]
fn secret_token_is_redacted_in_debug() {
    let t = SecretToken("bridge-secret-value".into());
    assert!(!format!("{t:?}").contains("bridge-secret-value"));
}
