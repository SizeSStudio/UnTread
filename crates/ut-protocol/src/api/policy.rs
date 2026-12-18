//! 几条要「算死」的规则：主、节点、客户端都调这里，不各写一份。
//!
//! 放在协议 crate 里是因为它们决定线上字段的含义（哪条 lane 带 `epoch`、
//! 桥令牌给多少 `self/`、`content_hash` 怎么算），写两份迟早不一致。

use super::types::{Domain, LaneId, OriginKind, ProjectId, RoleName, SelfScope};
use super::views::{ChannelKind, Identity, OutboxMeta, OutboxStatus, ThreadKind};

/// 席位 lane：主对话和我开的一般线程里、角色是 `main` / `fallback` 的那些。
///
/// 只有席位 lane 的 session 带 `epoch`（`Fence.epoch`），跟着席位换机器、换 slot。
/// 任务、复核、巡检、一键动作、飞书镜像都不是：它们开跑时挑当时的节点，
/// 之后按自己的 `attempt` 走（`TaskLifecycle`），席位换了不打断它们。
pub fn is_seat_lane(kind: ThreadKind, role: RoleName) -> bool {
    matches!(kind, ThreadKind::Main | ThreadKind::General)
        && matches!(role, RoleName::Main | RoleName::Fallback)
}

/// run 发生在哪：决定 `owner` 来源能拿多少 `self/`（§读5.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Venue {
    /// 我在客户端（桌面、安卓）的个人线程里。
    Client,
    /// 我和机器人的飞书私聊。
    Dm,
    /// 飞书群（含管理群）。
    Group,
    /// 工作台：项目里的线程、`domain = work` 的线程。
    Workbench,
}

impl Venue {
    /// 认不出的 lane 落到这一档：群（`owner` 只给条目级，旁人可能在看）。绝不落到 `Client`。
    pub const NARROWEST: Venue = Venue::Group;
}

/// 主对话 lane 的 id（schema.sql `lanes.id`）。
pub const MAIN_LANE_ID: &str = "console:main";
/// 飞书私聊镜像 lane 的 id 前缀（`feishu:dm:<人>`）。
pub const FEISHU_DM_LANE_PREFIX: &str = "feishu:dm:";
/// 我和机器人的私聊镜像 lane（schema.sql `lanes.id` 里唯一的私聊 lane）。
pub const OWNER_DM_LANE_ID: &str = "feishu:dm:owner";
/// 飞书群镜像 lane 的 id 前缀（`feishu:chat:<n>`）。
pub const FEISHU_CHAT_LANE_PREFIX: &str = "feishu:chat:";
/// 我在客户端开的一般线程（`th_<ms36><4hex>`）。
pub const THREAD_LANE_PREFIX: &str = "th_";
/// 任务 lane（`task:<task_id>`）。
pub const TASK_LANE_PREFIX: &str = "task:";
/// 一键动作的输出线程（`act:<id>`）。
pub const ACTION_LANE_PREFIX: &str = "act:";

/// run 的场所只看 lane，不看单条输入：签桥令牌、给 `RunStart` 填场所都调这一个（跨包只此一处）。
///
/// 同一条 lane 上所有 run 场所相同；插话不改场所，也就不改 `self_scope`（12 §3.2）。按顺序：
/// 1. 带 `project_id`（不论 `domain`）→ `Workbench`。
/// 2. `console:main`（kind `main`）→ `Client`：我在私聊里说的话也进主对话，同样是主对话（#359）。
/// 3. 飞书镜像（kind `feishu`）：只有我自己的私聊 `feishu:dm:owner` → `Dm`；别人的 `feishu:dm:*`
///    → [`Venue::NARROWEST`]（那是别人的会话，不能因为来源是我就给整份）；`feishu:chat:*` → `Group`。
/// 4. 一般线程 `th_*`：`domain = work` → `Workbench`，`personal` → `Client`。
/// 5. 任务 `task:*`、动作 `act:*`：`domain = work` → `Workbench`，`personal` → [`Venue::NARROWEST`]。
///    底线：任务、审批、系统事件触发的 run 不能整份读 `self/`（§读5.1），所以个人域的任务也不给 `Client`。
/// 6. 其余（kind 和 id 前缀对不上，比如 kind `main` 却不是 `console:main`、kind `feishu` 却不是这两种前缀）
///    → [`Venue::NARROWEST`]。库里 kind / domain 读不出来的 lane 也按这一档（调用方无法构造参数时用它）。
pub fn venue_for_lane(
    lane: &LaneId,
    kind: ThreadKind,
    domain: Domain,
    project: Option<&ProjectId>,
) -> Venue {
    if project.is_some() {
        return Venue::Workbench;
    }
    let id = lane.0.as_str();
    let by_domain = || match domain {
        Domain::Work => Venue::Workbench,
        Domain::Personal => Venue::Client,
    };
    let personal_or_workbench = |v: Venue| match domain {
        Domain::Personal => v,
        Domain::Work => Venue::Workbench,
    };
    let work_or_narrowest = || match domain {
        Domain::Work => Venue::Workbench,
        Domain::Personal => Venue::NARROWEST,
    };
    match kind {
        // Both are personal by construction; a work-domain copy (miswritten or edited) gets the workbench.
        ThreadKind::Main if id == MAIN_LANE_ID => personal_or_workbench(Venue::Client),
        ThreadKind::Feishu if id == OWNER_DM_LANE_ID => personal_or_workbench(Venue::Dm),
        ThreadKind::Feishu if id.starts_with(FEISHU_CHAT_LANE_PREFIX) => Venue::Group,
        ThreadKind::General if id.starts_with(THREAD_LANE_PREFIX) => by_domain(),
        ThreadKind::Task if id.starts_with(TASK_LANE_PREFIX) => work_or_narrowest(),
        ThreadKind::Action if id.starts_with(ACTION_LANE_PREFIX) => work_or_narrowest(),
        _ => Venue::NARROWEST,
    }
}

/// 签发桥令牌时按来源和场所算 `self_scope`，之后这个 run 里不再变（插话不升级，12 §3.2）。
///
/// - `owner` 在客户端或私聊：整份；在群或工作台：条目级（只提一两句）。
/// - `job` / `system`：条目级。
/// - 他人：不给。
pub fn self_scope(origin: OriginKind, venue: Venue) -> SelfScope {
    match (origin, venue) {
        (OriginKind::Owner, Venue::Client | Venue::Dm) => SelfScope::Full,
        (OriginKind::Owner, Venue::Group | Venue::Workbench) => SelfScope::Item,
        (OriginKind::Job | OriginKind::System, _) => SelfScope::Item,
        (OriginKind::Other, _) => SelfScope::None,
    }
}

/// `outbox.content_hash` 的原像：`sha256(outbox_preimage(..))`。
///
/// 身份、渠道、目标、附加信息（主题、抄送、回复哪条）和正文全部进哈希：
/// 批准锁住的是「以谁的名义、发到哪、发什么」，改了其中任何一项旧批准都失效。
/// 编码：`"ut-outbox/v1"`，然后每段 `u32` 大端长度 + 字节；`meta` 用结构体字段顺序的紧凑 JSON。
pub fn outbox_preimage(
    identity: Identity,
    channel: ChannelKind,
    target_ref: &str,
    meta: &OutboxMeta,
    body: &str,
) -> Vec<u8> {
    fn tag<T: serde::Serialize>(v: &T) -> String {
        // 单元枚举序列化成 JSON 字符串，去掉引号就是 snake_case 名。
        serde_json::to_string(v)
            .map(|s| s.trim_matches('"').to_owned())
            .unwrap_or_default()
    }
    let meta = serde_json::to_string(meta).unwrap_or_default();
    let fields = [
        tag(&identity).into_bytes(),
        tag(&channel).into_bytes(),
        target_ref.as_bytes().to_vec(),
        meta.into_bytes(),
        body.as_bytes().to_vec(),
    ];
    let mut out = b"ut-outbox/v1".to_vec();
    for f in &fields {
        let len = u32::try_from(f.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(f);
    }
    out
}

/// 哪些发件箱状态允许用户手动点「重试发送」（`Command::OutboxRetry`）。
///
/// 唯一真源：主侧发件箱与客户端按钮都调这里，不各写一份。
/// 集合：`failed | expired | awaiting_auth | unknown`。
/// 注意：`unknown` 绝不自动重发，只允许用户核实后手动重发（客户端卡片须标明「可能已发出」）。
pub fn outbox_retryable(status: OutboxStatus) -> bool {
    matches!(
        status,
        OutboxStatus::Failed
            | OutboxStatus::Expired
            | OutboxStatus::AwaitingAuth
            | OutboxStatus::Unknown
    )
}

/// v2 原像：在 v1 的五段之后再加卡上显示的目标名（`target_display`）。
///
/// 卡上写的「发到哪」和实际发到哪必须是同一个东西：显示名由发件箱按 `target_ref` 自己查，
/// 再一起锁进哈希，改了显示名旧批准同样失效。前缀 `"ut-outbox/v2"`，编码同 v1。
pub fn outbox_preimage_v2(
    identity: Identity,
    channel: ChannelKind,
    target_ref: &str,
    target_display: &str,
    meta: &OutboxMeta,
    body: &str,
) -> Vec<u8> {
    let v1 = outbox_preimage(identity, channel, target_ref, meta, body);
    let mut out = b"ut-outbox/v2".to_vec();
    out.extend_from_slice(&v1[b"ut-outbox/v1".len()..]);
    let len = u32::try_from(target_display.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(target_display.as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seat_lanes_are_main_and_general_threads_only() {
        assert!(is_seat_lane(ThreadKind::Main, RoleName::Main));
        assert!(is_seat_lane(ThreadKind::General, RoleName::Fallback));
        assert!(!is_seat_lane(ThreadKind::Task, RoleName::Main));
        assert!(!is_seat_lane(ThreadKind::General, RoleName::Review));
        assert!(!is_seat_lane(ThreadKind::Action, RoleName::Main));
    }

    #[test]
    fn self_scope_follows_origin_and_venue() {
        assert_eq!(self_scope(OriginKind::Owner, Venue::Dm), SelfScope::Full);
        assert_eq!(
            self_scope(OriginKind::Owner, Venue::Client),
            SelfScope::Full
        );
        assert_eq!(self_scope(OriginKind::Owner, Venue::Group), SelfScope::Item);
        assert_eq!(
            self_scope(OriginKind::Owner, Venue::Workbench),
            SelfScope::Item
        );
        assert_eq!(self_scope(OriginKind::Job, Venue::Dm), SelfScope::Item);
        assert_eq!(
            self_scope(OriginKind::System, Venue::Client),
            SelfScope::Item
        );
        assert_eq!(self_scope(OriginKind::Other, Venue::Dm), SelfScope::None);
    }

    #[test]
    fn venue_is_a_function_of_the_lane() {
        use Domain::{Personal, Work};
        let v = |id: &str, kind, domain, project: Option<&str>| {
            venue_for_lane(
                &LaneId::from(id),
                kind,
                domain,
                project.map(ProjectId::from).as_ref(),
            )
        };
        assert_eq!(
            v("console:main", ThreadKind::Main, Personal, None),
            Venue::Client
        );
        assert_eq!(
            v("th_a1", ThreadKind::General, Personal, None),
            Venue::Client
        );
        assert_eq!(
            v("th_a1", ThreadKind::General, Work, None),
            Venue::Workbench
        );
        assert_eq!(v("task:t1", ThreadKind::Task, Work, None), Venue::Workbench);
        // Personal tasks and actions are task-triggered runs: never the whole of self/.
        assert_eq!(
            v("act:x", ThreadKind::Action, Personal, None),
            Venue::NARROWEST
        );
        assert_eq!(
            v("task:t1", ThreadKind::Task, Personal, None),
            Venue::NARROWEST
        );
        // Only the owner's own DM mirror is a DM; someone else's DM is not.
        assert_eq!(
            v("feishu:dm:someone", ThreadKind::Feishu, Personal, None),
            Venue::NARROWEST
        );
        assert_eq!(
            v("feishu:dm:owner", ThreadKind::Feishu, Personal, None),
            Venue::Dm
        );
        assert_eq!(
            v("feishu:chat:3", ThreadKind::Feishu, Work, None),
            Venue::Group
        );
        // The main lane and the owner's DM give the whole only in the personal domain.
        assert_eq!(
            v("console:main", ThreadKind::Main, Work, None),
            Venue::Workbench
        );
        assert_eq!(
            v("feishu:dm:owner", ThreadKind::Feishu, Work, None),
            Venue::Workbench
        );
        // A project wins, personal domain or not.
        assert_eq!(
            v("th_a1", ThreadKind::General, Personal, Some("p1")),
            Venue::Workbench
        );
        assert_eq!(
            v("feishu:dm:owner", ThreadKind::Feishu, Personal, Some("p1")),
            Venue::Workbench
        );
    }

    #[test]
    fn unrecognized_lanes_fall_to_the_narrowest_venue() {
        assert_ne!(Venue::NARROWEST, Venue::Client);
        assert_eq!(
            self_scope(OriginKind::Owner, Venue::NARROWEST),
            SelfScope::Item
        );
        let cases = [
            ("th_x", ThreadKind::Main),
            ("feishu:x", ThreadKind::Feishu),
            ("console:main", ThreadKind::General),
            ("feishu:dm:owner", ThreadKind::General),
            ("weird", ThreadKind::Task),
            ("task:t1", ThreadKind::Action),
        ];
        for (id, kind) in cases {
            assert_eq!(
                venue_for_lane(&LaneId::from(id), kind, Domain::Personal, None),
                Venue::NARROWEST,
                "{id} as {kind:?}"
            );
        }
    }

    #[test]
    fn outbox_preimage_covers_every_field() {
        let meta = OutboxMeta::default();
        let base = outbox_preimage(Identity::Bot, ChannelKind::FeishuChat, "t1", &meta, "hi");
        assert_ne!(
            base,
            outbox_preimage(Identity::Owner, ChannelKind::FeishuChat, "t1", &meta, "hi")
        );
        assert_ne!(
            base,
            outbox_preimage(Identity::Bot, ChannelKind::FeishuDm, "t1", &meta, "hi")
        );
        assert_ne!(
            base,
            outbox_preimage(Identity::Bot, ChannelKind::FeishuChat, "t2", &meta, "hi")
        );
        let with_subject = OutboxMeta {
            subject: Some("s".into()),
            ..OutboxMeta::default()
        };
        assert_ne!(
            base,
            outbox_preimage(
                Identity::Bot,
                ChannelKind::FeishuChat,
                "t1",
                &with_subject,
                "hi"
            )
        );
        // 长度前缀防拼接歧义：("t1", "hi") 与 ("t1h", "i") 不同。
        assert_ne!(
            base,
            outbox_preimage(Identity::Bot, ChannelKind::FeishuChat, "t1h", &meta, "i")
        );
    }

    #[test]
    fn outbox_retryable_matches_canonical_status_set() {
        assert!(outbox_retryable(OutboxStatus::Failed));
        assert!(outbox_retryable(OutboxStatus::Expired));
        assert!(outbox_retryable(OutboxStatus::AwaitingAuth));
        assert!(outbox_retryable(OutboxStatus::Unknown));

        assert!(!outbox_retryable(OutboxStatus::QueuedUnsent));
        assert!(!outbox_retryable(OutboxStatus::Approved));
        assert!(!outbox_retryable(OutboxStatus::Rejected));
        assert!(!outbox_retryable(OutboxStatus::Sending));
        assert!(!outbox_retryable(OutboxStatus::Sent));
        assert!(!outbox_retryable(OutboxStatus::Invalidated));
    }

    #[test]
    fn outbox_preimage_v2_covers_the_display_name() {
        let meta = OutboxMeta::default();
        let a = outbox_preimage_v2(
            Identity::Owner,
            ChannelKind::FeishuChat,
            "t1",
            "A 群",
            &meta,
            "hi",
        );
        let b = outbox_preimage_v2(
            Identity::Owner,
            ChannelKind::FeishuChat,
            "t1",
            "B 群",
            &meta,
            "hi",
        );
        assert_ne!(a, b);
        assert_ne!(
            a,
            outbox_preimage(Identity::Owner, ChannelKind::FeishuChat, "t1", &meta, "hi")
        );
        assert!(a.starts_with(b"ut-outbox/v2"));
    }

    #[test]
    fn outbox_preimage_v2_preserves_none_feishu_card_and_hashes_card_fields() {
        use super::super::views::{FeishuCardAction, FeishuCardField, FeishuCardSpec};

        let meta_default = OutboxMeta::default();
        assert_eq!(
            serde_json::to_string(&meta_default).unwrap(),
            r#"{"cc":[]}"#
        );
        let base = outbox_preimage_v2(
            Identity::Owner,
            ChannelKind::FeishuChat,
            "t1",
            "项目群",
            &meta_default,
            "进度更新",
        );

        let card = FeishuCardSpec {
            header: "本周进度".into(),
            subtitle: Some("香港 AA 交付线".into()),
            tag: Some("同步".into()),
            tone: Some("blue".into()),
            metrics: vec![],
            fields: vec![FeishuCardField {
                label: "状态".into(),
                value: "正常".into(),
            }],
            sections: vec![],
            note: Some("详情见周报".into()),
            actions: vec![FeishuCardAction {
                label: "查看详情".into(),
                primary: true,
                url: Some("https://example.com/report".into()),
            }],
        };
        let with_card = OutboxMeta {
            feishu_card: Some(Box::new(card.clone())),
            ..OutboxMeta::default()
        };
        let h_card = outbox_preimage_v2(
            Identity::Owner,
            ChannelKind::FeishuChat,
            "t1",
            "项目群",
            &with_card,
            "进度更新",
        );
        assert_ne!(base, h_card);

        let with_mentions = OutboxMeta {
            feishu_card: Some(Box::new(card.clone())),
            mentions: vec!["张三".into()],
            ..OutboxMeta::default()
        };
        let h_mentions = outbox_preimage_v2(
            Identity::Owner,
            ChannelKind::FeishuChat,
            "t1",
            "项目群",
            &with_mentions,
            "进度更新",
        );
        assert_ne!(h_card, h_mentions);

        let mut modified_card = card;
        modified_card.header = "下周计划".into();
        let with_other_header = OutboxMeta {
            feishu_card: Some(Box::new(modified_card)),
            ..OutboxMeta::default()
        };
        let h_other = outbox_preimage_v2(
            Identity::Owner,
            ChannelKind::FeishuChat,
            "t1",
            "项目群",
            &with_other_header,
            "进度更新",
        );
        assert_ne!(h_card, h_other);

        // Issue #507: attachments participate in `outbox_preimage_v2` and `GroupWorker` is non-seat.
        let with_att = OutboxMeta {
            attachments: vec![super::super::views::OutboxAttachment {
                blob: Some(super::super::types::BlobRef(
                    "blob:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                )),
                path: None,
                name: "Draft_v2.docx".into(),
                mime: None,
            }],
            ..OutboxMeta::default()
        };
        let h_att = outbox_preimage_v2(
            Identity::Bot,
            ChannelKind::FeishuChat,
            "t1",
            "项目群",
            &with_att,
            "进度更新",
        );
        let h_plain_bot = outbox_preimage_v2(
            Identity::Bot,
            ChannelKind::FeishuChat,
            "t1",
            "项目群",
            &OutboxMeta::default(),
            "进度更新",
        );
        assert_ne!(h_plain_bot, h_att);
        assert!(!is_seat_lane(ThreadKind::Feishu, RoleName::GroupWorker));
        assert!(!is_seat_lane(ThreadKind::General, RoleName::GroupWorker));
    }
}
