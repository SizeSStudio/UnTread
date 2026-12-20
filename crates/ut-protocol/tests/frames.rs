//! 样例文件能解析、帧能往返、口令不进 Debug。

use std::path::PathBuf;

use ut_protocol::api::project::{ActionRun, AgentRun, OutboundSpec, ProjectFile};
use ut_protocol::api::roles::RolesFile;
use ut_protocol::api::types::*;
use ut_protocol::api::views::{
    BriefingView, KbOverviewView, KbSearchReply, ProjectEventCategory, ProjectEventView,
    ProjectEventsReply, TodayBriefingReply,
};
use ut_protocol::api::{
    ClientFrame, Command, Decision, HubFrame, QueryResult, Reply, WriteAck, WriteResult,
};
use ut_protocol::node::{
    AgentEvent, AgentEventFrame, BridgeGrant, Fence, NodeCmd, NodeCommand, NodeFrame, TurnInput,
};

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
fn project_aliases_and_dir_branch_are_optional() {
    let f: ProjectFile =
        serde_yaml_ng::from_str(&docs("ut-project.example.yaml")).expect("ut-project.example.yaml");
    assert_eq!(f.aliases, vec!["PRJ-9001", "Dock-Alpha"]);
    assert_eq!(f.dirs[0].branch.as_deref(), Some("develop"));
    assert_eq!(f.dirs[1].branch, None);

    // 老文件没有这两个字段照样解析，序列化时也不多出来。
    let old: ProjectFile =
        serde_yaml_ng::from_str("version: 1\nname: x\ndirs:\n  - path: .\n").unwrap();
    assert!(old.aliases.is_empty() && old.dirs[0].branch.is_none());
    let json = serde_json::to_value(&old).unwrap();
    assert!(json.get("aliases").is_none());
    assert!(json["dirs"][0].get("branch").is_none());
}

#[test]
fn example_agent_actions_use_session_roles() {
    let f: ProjectFile =
        serde_yaml_ng::from_str(&docs("ut-project.example.yaml")).expect("ut-project.example.yaml");
    for a in &f.actions {
        if let ActionRun::Agent(AgentRun {
            role: Some(role), ..
        }) = &a.run
        {
            // 一次性调用的角色关工具、没有 MCP，写不了发件箱。
            assert!(
                matches!(
                    role,
                    RoleName::Main | RoleName::Fallback | RoleName::Patrol | RoleName::Review
                ),
                "{}: {role:?} 没有 MCP",
                a.id
            );
        }
    }
}

#[test]
fn action_cannot_run_on_hub() {
    let yaml = "version: 1\nname: x\nactions:\n  - id: a\n    title: t\n    run: { command: ls }\n    node: hub\n";
    assert!(serde_yaml_ng::from_str::<ProjectFile>(yaml).is_err());
    let ok = yaml.replace("node: hub", "node: seat");
    assert!(serde_yaml_ng::from_str::<ProjectFile>(&ok).is_ok());
}

#[test]
fn patrol_role_cannot_be_writable() {
    let yaml = "version: 1\nname: x\nroles:\n  patrol: main\n";
    assert!(serde_yaml_ng::from_str::<ProjectFile>(yaml).is_err());
    let ok = yaml.replace("patrol: main", "patrol: review");
    assert!(serde_yaml_ng::from_str::<ProjectFile>(&ok).is_ok());
}

#[test]
fn bot_cannot_send_email() {
    let yaml = "version: 1\nname: x\noutbound:\n  - as: bot\n    id: b\n    channel: { kind: email, to: [someone] }\n";
    assert!(serde_yaml_ng::from_str::<ProjectFile>(yaml).is_err());
    let owner = yaml.replace("as: bot", "as: owner");
    assert!(serde_yaml_ng::from_str::<ProjectFile>(&owner).is_ok());
}

#[test]
fn pair_request_role_comes_from_invite() {
    // 设备自报的 role 被忽略：类型里没有这个字段，角色只看邀请记录。
    let json = serde_json::json!({
        "t": "pair",
        "invite_secret": "x",
        "public_key": "pk",
        "name": "n",
        "platform": "linux",
        "role": "node"
    });
    let ClientFrame::Pair(req) = serde_json::from_value::<ClientFrame>(json).unwrap() else {
        panic!("pair 帧");
    };
    let back = serde_json::to_value(&req).unwrap();
    assert!(back.get("role").is_none());
}

#[test]
fn auth_transcript_binds_channel() {
    let hub = HubId::from("hub-a");
    let a = auth_transcript(&[1; 32], &hub, b"nonce");
    assert!(a.starts_with(AUTH_CONTEXT));
    assert_ne!(a, auth_transcript(&[2; 32], &hub, b"nonce"));
    assert_ne!(
        a,
        auth_transcript(&[1; 32], &HubId::from("hub-b"), b"nonce")
    );
    assert_ne!(a, auth_transcript(&[1; 32], &hub, b"nonce2"));
}

#[test]
fn new_run_prompt_carries_bridge_and_interject_does_not() {
    let fence = Fence {
        lane: LaneId::from("console:main"),
        run: RunId::from("r_2"),
        attempt: 1,
        epoch: Some(3),
    };
    let input = TurnInput {
        text: "第二轮".into(),
        attachments: vec![],
        inputs: vec![],
    };
    let new_run = NodeCommand {
        id: "c1".into(),
        cmd: NodeCmd::Prompt {
            fence: fence.clone(),
            input: input.clone(),
            interject: false,
            bridge: Some(BridgeGrant {
                token: SecretToken("fresh".into()),
                expires_at: 1,
            }),
            agent: None,
        },
    };
    let v = serde_json::to_value(&new_run).unwrap();
    assert_eq!(v["cmd"]["bridge"]["token"], "fresh");
    assert_eq!(serde_json::from_value::<NodeCommand>(v).unwrap(), new_run);

    let interject = NodeCmd::Prompt {
        fence,
        input,
        interject: true,
        bridge: None,
        agent: None,
    };
    assert!(
        serde_json::to_value(&interject)
            .unwrap()
            .get("bridge")
            .is_none()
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
fn every_folio_query_result_roundtrips_through_internal_tags() {
    let event = ProjectEventView {
        can_reassign: false,
        id: "evt_1".into(),
        project_id: Some(ProjectId::from("proj_1")),
        category: ProjectEventCategory::Note,
        title: "决定".into(),
        summary: "保留这条备注".into(),
        source: "user".into(),
        occurred_at: 1_700_000_000_000,
        thread_id: None,
        outbox_id: None,
        quote: Some("原话".into()),
        source_path: Some("/tmp/archive/note.md".into()),
        source_url: Some("https://example.test/note".into()),
    };
    let briefing = BriefingView {
        date_label: "2026-12-13".into(),
        generated_at: 1_700_000_000_000,
        verdict: "继续推进".into(),
        must_reply_count: 2,
        source_label: "巡检".into(),
        whisper: Some("留意卡点".into()),
        water_level: None,
        dream_diff: None,
        buffered_night_count: 0,
        learned_recent: vec![],
    };
    let results = [
        QueryResult::ProjectEvents(ProjectEventsReply {
            events: vec![],
            status_snapshots: vec![],
        }),
        QueryResult::ProjectEvents(ProjectEventsReply {
            events: vec![event],
            status_snapshots: vec![ut_protocol::api::views::ProjectStatusSnapshot {
                id: "snap_1".into(),
                label: "工程现状".into(),
                summary: "现场联调阶段，近两周无高危阻断".into(),
                source: "sdlc_item".into(),
                updated_at: 1_700_000_000_000,
                source_path: Some("/tmp/archive/sdlc.md".into()),
                source_url: None,
            }],
        }),
        QueryResult::TodayBriefing(TodayBriefingReply { briefing: None }),
        QueryResult::TodayBriefing(TodayBriefingReply {
            briefing: Some(briefing),
        }),
        QueryResult::KbOverview(KbOverviewView {
            engine: "ut-kb".into(),
            freshness: "fresh".into(),
            last_updated_at: None,
            entities: 1,
            documents: 2,
            chunks: 3,
            events: 4,
            claims: 5,
            capture_pending: 0,
            source: "local".into(),
        }),
        QueryResult::KbSearch(KbSearchReply {
            hits: vec![],
            source: "local".into(),
            freshness: "fresh".into(),
            last_updated_at: None,
        }),
    ];
    for result in results {
        let frame = HubFrame::Reply {
            id: 9,
            reply: Box::new(Reply::Ok {
                result: result.clone(),
            }),
        };
        let json = serde_json::to_value(&frame).expect("folio result must serialize");
        assert!(json["reply"]["result"]["q"].is_string(), "{json}");
        assert_eq!(serde_json::from_value::<HubFrame>(json).unwrap(), frame);

        let encoded = serde_json::to_string(&result).expect("query result must serialize");
        assert_eq!(
            serde_json::from_str::<QueryResult>(&encoded).unwrap(),
            result
        );
    }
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
