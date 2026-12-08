//! 事件流（§触6.4）：持久事件有 `seq`、断线能补；增量和心跳没有 `seq`，丢了靠快照补。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::types::{ItemId, RunId, Seq, TsMs};
use super::views::{EntityKind, EntityView, HubStatus};

/// 「某个实体变了」：内容是发送时现取的最新视图，重放幂等，中间态可被合并。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Durable {
    pub seq: Seq,
    pub ts: TsMs,
    pub change: Change,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    Upsert { data: Box<EntityView> },
    Delete { entity: EntityKind, id: String },
}

/// token 增量。只发给展开了这一项的连接；`chunk_seq` 不是上次加一就丢掉等快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Delta {
    pub run: RunId,
    pub item: ItemId,
    pub chunk_seq: u32,
    pub text: String,
}

/// 运行中条目的全文快照；`chunk_seq` = 已含几段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Snapshot {
    pub run: RunId,
    pub item: ItemId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub chunk_seq: u32,
}

/// 20 秒一次；带最新 `seq`，被权限滤掉的事件也让游标前进。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Beat {
    pub seq: Seq,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<HubStatus>,
}
