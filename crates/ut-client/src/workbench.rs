//! UI-independent desktop workbench state for S0 probe P1 (12 §5.1, §5.3).
//!
//! All data here is fictitious: no real Feishu IDs, hostnames, emails, or personal records.

use std::path::PathBuf;

/// Display layout mode for the diff panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffViewMode {
    #[default]
    Split,
    Unified,
}

/// Speaker role in a project thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Agent,
}

/// Metadata (and raw bytes or local file path for G3 streaming upload) of an attachment in the composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentMeta {
    pub id: u64,
    pub name: String,
    pub mime: String,
    pub size_bytes: u64,
    pub bytes: Vec<u8>,
    /// Optional local file path streamed off the UI thread (G3) without loading full file into RAM.
    pub path: Option<PathBuf>,
}

impl AttachmentMeta {
    /// Human-readable short chip label, e.g. `screenshot.png (12 KB)`.
    pub fn chip_label(&self) -> String {
        if self.size_bytes >= 1024 {
            format!("{} ({} KB)", self.name, self.size_bytes / 1024)
        } else {
            format!("{} ({} B)", self.name, self.size_bytes)
        }
    }
}

/// A single turn in a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadMessage {
    pub id: u64,
    pub role: MessageRole,
    pub markdown: String,
    pub attachments: Vec<AttachmentMeta>,
    pub streaming: bool,
}

/// Fictitious diff attached to a thread to exercise `DiffView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDiff {
    pub file_path: String,
    pub language: String,
    pub old_text: String,
    pub new_text: String,
}

/// One active agent thread inside a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRecord {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub agent_label: String,
    pub waiting_items: usize,
    pub messages: Vec<ThreadMessage>,
    pub diff: ThreadDiff,
}

/// One workspace project shown in the left sidebar (12 §5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub directory: Option<String>,
    pub waiting_items: usize,
}

/// Pure composer draft state with IME `composing` protection (12 §5.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposerState {
    pub draft: String,
    pub composing: bool,
    pub composing_text: String,
    pub attachments: Vec<AttachmentMeta>,
    next_attachment_id: u64,
}

/// Result produced when a valid submission is accepted by [`ComposerState::take_submission`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerSubmission {
    pub text: String,
    pub attachments: Vec<AttachmentMeta>,
}

impl ComposerState {
    /// Updates the draft from user input.
    pub fn set_draft(&mut self, text: impl Into<String>) {
        self.draft = text.into();
    }

    /// Tracks active CJK IME composition so Enter never submits mid-pinyin.
    pub fn set_composition(&mut self, composing: bool, text: impl Into<String>) {
        self.composing = composing;
        self.composing_text = if composing {
            text.into()
        } else {
            String::new()
        };
    }

    /// Attaches a pasted screenshot or file (metadata only, e.g. legacy P1 probe).
    pub fn add_attachment(&mut self, name: String, mime: String, size_bytes: u64) -> u64 {
        self.add_attachment_with_bytes(name, mime, size_bytes, Vec::new())
    }

    /// Attaches a pasted screenshot or file carrying its raw payload bytes for `BlobPut` upload.
    pub fn add_attachment_with_bytes(
        &mut self,
        name: String,
        mime: String,
        size_bytes: u64,
        bytes: Vec<u8>,
    ) -> u64 {
        self.next_attachment_id += 1;
        let id = self.next_attachment_id;
        let effective_size = if size_bytes > 0 {
            size_bytes
        } else {
            bytes.len() as u64
        };
        self.attachments.push(AttachmentMeta {
            id,
            name,
            mime,
            size_bytes: effective_size,
            bytes,
            path: None,
        });
        id
    }

    /// Attaches a local file by path for G3 off-UI-thread streaming upload (never loads bytes into RAM here).
    pub fn add_attachment_from_path(&mut self, name: String, mime: String, path: PathBuf) -> u64 {
        self.next_attachment_id += 1;
        let id = self.next_attachment_id;
        let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        self.attachments.push(AttachmentMeta {
            id,
            name,
            mime,
            size_bytes,
            bytes: Vec::new(),
            path: Some(path),
        });
        id
    }

    /// Removes an attachment chip by id.
    pub fn remove_attachment(&mut self, id: u64) {
        self.attachments.retain(|a| a.id != id);
    }

    /// Whether the composer may submit right now. Always false during IME composition.
    pub fn can_submit(&self) -> bool {
        !self.composing && (!self.draft.trim().is_empty() || !self.attachments.is_empty())
    }

    /// Consumes the draft and attachments if submission is allowed; returns `None` if
    /// IME composition is active or the composer is empty.
    pub fn take_submission(&mut self) -> Option<ComposerSubmission> {
        if !self.can_submit() {
            return None;
        }
        let text = self.draft.trim().to_owned();
        self.draft.clear();
        let attachments = std::mem::take(&mut self.attachments);
        Some(ComposerSubmission { text, attachments })
    }
}

/// Complete UI-independent state for the P1 desktop workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkbenchState {
    pub projects: Vec<ProjectRecord>,
    pub threads: Vec<ThreadRecord>,
    pub active_project_id: String,
    pub active_thread_id: String,
    pub diff_mode: DiffViewMode,
    pub composer: ComposerState,
    next_message_id: u64,
}

/// Fictitious Chinese streaming Markdown chunks simulating an agent reply
/// with CJK bold punctuation, inline code, and an initially unclosed code fence.
pub const DEMO_STREAM_CHUNKS: &[&str] = &[
    "收到，正在检查 **流式 Markdown 渲染：**",
    "先验证中文标点紧挨加粗边界，以及 `TextView` 在高频增量追加下的稳定性。\n\n",
    "关键补丁片段如下（注意围栏尚未闭合）：\n```rust\n",
    "pub fn heal_tail(input: &str) -> String {\n",
    "    let (_, tail) = split_stable_and_tail(input);\n",
    "    heal_streaming_markdown(tail)\n",
    "}\n",
    "```\n\n",
    "| 指标 | 目标门槛 | 当前状态 |\n",
    "| --- | --- | --- |\n",
    "| macOS 冷启 | ≤ 250 ms | 实测中 |\n",
    "| 空载内存 RSS | ≤ 45 MB | 实测中 |\n",
];

impl WorkbenchState {
    /// Creates the P1 probe workbench pre-populated with fictitious projects, threads, and diffs.
    pub fn demo() -> Self {
        let projects = vec![
            ProjectRecord {
                id: "proj-alpha".to_owned(),
                name: "项目 Alpha · 桌面探针".to_owned(),
                summary: "v0.30 纯 Rust 客户端骨架".to_owned(),
                directory: Some("/workspace/demo-alpha".to_owned()),
                waiting_items: 2,
            },
            ProjectRecord {
                id: "proj-beta".to_owned(),
                name: "项目 Beta · 巡检工作台".to_owned(),
                summary: "状态页与发件箱草稿预检".to_owned(),
                directory: None,
                waiting_items: 1,
            },
        ];

        let threads = vec![
            ThreadRecord {
                id: "thread-stream".to_owned(),
                project_id: "proj-alpha".to_owned(),
                title: "流式中文 Markdown 探针".to_owned(),
                agent_label: "主席位 · Mac · agy".to_owned(),
                waiting_items: 1,
                messages: vec![
                    ThreadMessage {
                        id: 1,
                        role: MessageRole::User,
                        markdown: "验证流式中文 Markdown 追加、未闭合代码围栏补齐与 DiffView 渲染。".to_owned(),
                        attachments: Vec::new(),
                        streaming: false,
                    },
                    ThreadMessage {
                        id: 2,
                        role: MessageRole::Agent,
                        markdown: concat!(
                            "已建立 **P1 桌面骨架：**包含项目列表、线程切换、流式回复和差异视图。\n\n",
                            "```rust\n",
                            "fn verify_fence_healing() -> bool {\n",
                            "    true // 未闭合围栏会在渲染前自动补齐\n",
                            "}\n",
                            "```"
                        )
                        .to_owned(),
                        attachments: Vec::new(),
                        streaming: false,
                    },
                ],
                diff: ThreadDiff {
                    file_path: "crates/ut-client/src/markdown_stream.rs".to_owned(),
                    language: "rust".to_owned(),
                    old_text: concat!(
                        "pub fn heal_streaming_fences(chunked_md: &str) -> String {\n",
                        "    let mut fence_open = false;\n",
                        "    for line in chunked_md.lines() {\n",
                        "        if line.trim_start().starts_with(\"```\") {\n",
                        "            fence_open = !fence_open;\n",
                        "        }\n",
                        "    }\n",
                        "    chunked_md.to_owned()\n",
                        "}\n"
                    )
                    .to_owned(),
                    new_text: concat!(
                        "pub fn heal_streaming_fences(chunked_md: &str) -> String {\n",
                        "    let Some((marker, len)) = open_fence_state(chunked_md) else {\n",
                        "        return chunked_md.to_owned();\n",
                        "    };\n",
                        "    let mut out = String::with_capacity(chunked_md.len() + len + 2);\n",
                        "    out.push_str(chunked_md);\n",
                        "    if !out.ends_with('\\n') {\n",
                        "        out.push('\\n');\n",
                        "    }\n",
                        "    out.extend(std::iter::repeat_n(marker, len));\n",
                        "    out\n",
                        "}\n"
                    )
                    .to_owned(),
                },
            },
            ThreadRecord {
                id: "thread-ime".to_owned(),
                project_id: "proj-alpha".to_owned(),
                title: "输入框 IME 与截图粘贴".to_owned(),
                agent_label: "主席位 · Mac · agy".to_owned(),
                waiting_items: 1,
                messages: vec![
                    ThreadMessage {
                        id: 3,
                        role: MessageRole::User,
                        markdown: "确认拼音组合期间按回车不会误发，且 ⌘V 截图能作为附件挂载。".to_owned(),
                        attachments: Vec::new(),
                        streaming: false,
                    },
                    ThreadMessage {
                        id: 4,
                        role: MessageRole::Agent,
                        markdown: "已接入多行 `Input`：`on_composition_change` 跟踪组合态，提交前显式拦住 `composing == true`；`on_paste` 接收剪贴板图片字节并生成附件标签。".to_owned(),
                        attachments: Vec::new(),
                        streaming: false,
                    },
                ],
                diff: ThreadDiff {
                    file_path: "crates/ut-app/src/ui/composer.rs".to_owned(),
                    language: "rust".to_owned(),
                    old_text: concat!(
                        "pub fn can_submit(draft: &str) -> bool {\n",
                        "    !draft.trim().is_empty()\n",
                        "}\n"
                    )
                    .to_owned(),
                    new_text: concat!(
                        "pub fn can_submit(draft: &str, composing: bool, has_files: bool) -> bool {\n",
                        "    !composing && (!draft.trim().is_empty() || has_files)\n",
                        "}\n"
                    )
                    .to_owned(),
                },
            },
            ThreadRecord {
                id: "thread-outbox".to_owned(),
                project_id: "proj-beta".to_owned(),
                title: "发件箱草稿预检样例".to_owned(),
                agent_label: "巡检席位 · VPS · claude".to_owned(),
                waiting_items: 1,
                messages: vec![
                    ThreadMessage {
                        id: 5,
                        role: MessageRole::Agent,
                        markdown: "巡检摘要（虚构数据）：发现 1 条待确认外发草稿，等待你在工作台审核后发送。".to_owned(),
                        attachments: Vec::new(),
                        streaming: false,
                    },
                ],
                diff: ThreadDiff {
                    file_path: "crates/ut-client/src/workbench.rs".to_owned(),
                    language: "rust".to_owned(),
                    old_text: "const WAITING_BADGE: &str = \"idle\";\n".to_owned(),
                    new_text: "const WAITING_BADGE: &str = \"等你 3\";\n".to_owned(),
                },
            },
        ];

        Self {
            projects,
            threads,
            active_project_id: "proj-alpha".to_owned(),
            active_thread_id: "thread-stream".to_owned(),
            diff_mode: DiffViewMode::Split,
            composer: ComposerState::default(),
            next_message_id: 10,
        }
    }

    /// Total pending items across all projects for the menu bar tray badge (`等你 N`).
    pub fn total_waiting(&self) -> usize {
        self.projects.iter().map(|p| p.waiting_items).sum()
    }

    /// Returns the currently selected project.
    pub fn active_project(&self) -> Option<&ProjectRecord> {
        self.projects
            .iter()
            .find(|p| p.id == self.active_project_id)
    }

    /// Returns the currently selected thread.
    pub fn active_thread(&self) -> Option<&ThreadRecord> {
        self.threads.iter().find(|t| t.id == self.active_thread_id)
    }

    /// Returns all threads belonging to the active project.
    pub fn threads_for_active_project(&self) -> Vec<&ThreadRecord> {
        self.threads
            .iter()
            .filter(|t| t.project_id == self.active_project_id)
            .collect()
    }

    /// Selects a project and automatically focuses its first thread if needed.
    pub fn select_project(&mut self, project_id: &str) {
        if !self.projects.iter().any(|p| p.id == project_id) {
            return;
        }
        self.active_project_id = project_id.to_owned();
        let active_belongs = self
            .threads
            .iter()
            .any(|t| t.id == self.active_thread_id && t.project_id == project_id);
        if !active_belongs
            && let Some(first) = self.threads.iter().find(|t| t.project_id == project_id)
        {
            self.active_thread_id = first.id.clone();
        }
    }

    /// Switches directly to a thread and syncs the active project id.
    pub fn select_thread(&mut self, thread_id: &str) {
        if let Some(thread) = self.threads.iter().find(|t| t.id == thread_id) {
            self.active_project_id = thread.project_id.clone();
            self.active_thread_id = thread.id.clone();
        }
    }

    /// Updates a project's workspace directory (e.g. from `rfd` folder picker).
    pub fn set_project_directory(&mut self, project_id: &str, directory: String) {
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) {
            project.directory = Some(directory);
        }
    }

    /// Toggles `DiffView` between split and unified presentation.
    pub fn toggle_diff_mode(&mut self) {
        self.diff_mode = match self.diff_mode {
            DiffViewMode::Split => DiffViewMode::Unified,
            DiffViewMode::Unified => DiffViewMode::Split,
        };
    }

    /// Starts a new streaming agent turn on the specified thread and returns its message id.
    pub fn start_agent_stream(&mut self, thread_id: &str) -> Option<u64> {
        let thread = self.threads.iter_mut().find(|t| t.id == thread_id)?;
        self.next_message_id += 1;
        let id = self.next_message_id;
        thread.messages.push(ThreadMessage {
            id,
            role: MessageRole::Agent,
            markdown: String::new(),
            attachments: Vec::new(),
            streaming: true,
        });
        Some(id)
    }

    /// Appends a streaming Markdown chunk to a specific message in a thread.
    pub fn append_stream_chunk(&mut self, thread_id: &str, message_id: u64, chunk: &str) -> bool {
        let Some(thread) = self.threads.iter_mut().find(|t| t.id == thread_id) else {
            return false;
        };
        let Some(msg) = thread.messages.iter_mut().find(|m| m.id == message_id) else {
            return false;
        };
        msg.markdown.push_str(chunk);
        true
    }

    /// Marks an in-flight streaming message as completed.
    pub fn finish_agent_stream(&mut self, thread_id: &str, message_id: u64) -> bool {
        let Some(thread) = self.threads.iter_mut().find(|t| t.id == thread_id) else {
            return false;
        };
        let Some(msg) = thread.messages.iter_mut().find(|m| m.id == message_id) else {
            return false;
        };
        msg.streaming = false;
        true
    }

    /// Submits the current composer draft into the active thread if allowed.
    pub fn submit_composer(&mut self) -> Option<u64> {
        let submission = self.composer.take_submission()?;
        let thread = self
            .threads
            .iter_mut()
            .find(|t| t.id == self.active_thread_id)?;
        self.next_message_id += 1;
        let id = self.next_message_id;
        let markdown = if submission.text.is_empty() {
            format!("（已附 {} 个截图/文件）", submission.attachments.len())
        } else {
            submission.text
        };
        thread.messages.push(ThreadMessage {
            id,
            role: MessageRole::User,
            markdown,
            attachments: submission.attachments,
            streaming: false,
        });
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_project_and_thread_keeps_selection_consistent() {
        let mut wb = WorkbenchState::demo();
        assert_eq!(wb.active_project_id, "proj-alpha");
        assert_eq!(wb.active_thread_id, "thread-stream");
        assert_eq!(wb.total_waiting(), 3);

        wb.select_thread("thread-ime");
        assert_eq!(wb.active_thread_id, "thread-ime");
        assert_eq!(wb.active_project_id, "proj-alpha");

        wb.select_project("proj-beta");
        assert_eq!(wb.active_project_id, "proj-beta");
        assert_eq!(wb.active_thread_id, "thread-outbox");
    }

    #[test]
    fn composer_blocks_submission_while_ime_composing() {
        let mut wb = WorkbenchState::demo();
        wb.composer.set_draft("你好");
        wb.composer.set_composition(true, "shijie");
        assert!(!wb.composer.can_submit());
        assert!(wb.submit_composer().is_none());

        wb.composer.set_composition(false, "");
        wb.composer.set_draft("你好世界");
        let msg_id = wb.submit_composer().expect("should submit after IME ends");
        assert!(msg_id > 0);
        assert!(wb.composer.draft.is_empty());
        assert_eq!(
            wb.active_thread()
                .unwrap()
                .messages
                .last()
                .unwrap()
                .markdown,
            "你好世界"
        );
    }

    #[test]
    fn streaming_append_and_attachment_submission_work() {
        let mut wb = WorkbenchState::demo();
        let stream_id = wb.start_agent_stream("thread-stream").unwrap();
        for chunk in DEMO_STREAM_CHUNKS {
            assert!(wb.append_stream_chunk("thread-stream", stream_id, chunk));
        }
        assert!(wb.finish_agent_stream("thread-stream", stream_id));
        let last = wb.active_thread().unwrap().messages.last().unwrap();
        assert!(!last.streaming);
        assert!(last.markdown.contains("```rust"));
        assert!(last.markdown.contains("macOS 冷启"));

        let att_id =
            wb.composer
                .add_attachment("screenshot.png".to_owned(), "image/png".to_owned(), 4096);
        assert_eq!(wb.composer.attachments.len(), 1);
        assert_eq!(
            wb.composer.attachments[0].chip_label(),
            "screenshot.png (4 KB)"
        );
        wb.submit_composer().expect("attachment-only submit works");
        assert!(wb.composer.attachments.is_empty());
        wb.composer.remove_attachment(att_id);
    }
}
