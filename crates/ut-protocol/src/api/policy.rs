//! 几条要「算死」的规则：主、节点、客户端都调这里，不各写一份。
//!
//! 放在协议 crate 里是因为它们决定线上字段的含义（哪条 lane 带 `epoch`、
//! 桥令牌给多少 `self/`、`content_hash` 怎么算），写两份迟早不一致。

use super::types::{OriginKind, RoleName, SelfScope};
use super::views::{ChannelKind, Identity, OutboxMeta, ThreadKind};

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
}
