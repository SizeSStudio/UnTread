// Deterministic L2 semantic document classification across the 8 canonical doc_class buckets.
// Pure, zero-dependency, erasable TypeScript (Node >= 24).
import { basename, extname } from "node:path";
import { DOC_CLASSES, type DocClass, type LifecycleStatus } from "../types.ts";

export interface DocClassInput {
  kind: string;
  category?: string;
  domain?: string;
  uri: string;
  title: string;
  lifecycleStatus?: LifecycleStatus;
}

export interface DocClassResult {
  docClass: DocClass;
  confidence: number;
  reason: string;
}

const DOC_CLASS_SET = new Set<string>(DOC_CLASSES);

export function isValidDocClass(v: unknown): v is DocClass {
  return typeof v === "string" && DOC_CLASS_SET.has(v);
}

const CODE_PR_KINDS = new Set([
  "repo_card",
  "git_pr",
  "git_mr",
  "git_issue",
  "sdlc_item",
  "jira_issue",
]);

const COMMS_LOG_KINDS = new Set([
  "session_digest",
  "feishu_chat",
  "feishu_dm",
  "feishu_mail",
]);

const DECK_COMPAT_KINDS = new Set(["pdf", "html", "docx"]);

const DRAFT_PATH_RE = /(?:^|\/)(?:scratch|wip|drafts?|tmp|temp|sandbox)(?:\/|$)/i;
const DRAFT_NAME_RE =
  /(?:^|[\s._-]|(?<=[\u4e00-\u9fff]))(?:draft|wip|草稿|暂存|待定|初稿)(?=$|[\s._-]|[\u4e00-\u9fff])/i;

const CODE_PR_BASENAME_RE = /^(?:readme|changelog|contributing)\.md$/i;

const COMMS_LOG_RE = /(?:会议纪要|纪要|meeting[\s_-]?notes?|minutes|周会|复盘会|讨论记录)/i;

const DATA_LEDGER_RE =
  /(?:报价|预算|排期|台账|清单|明细|指标|budget|schedule|pricing|ledger|tracker|(?:^|[^a-z])bom(?:$|[^a-z]))/i;

const DECISION_BASENAME_RE = /^decisions?\.md$/i;
const DECISION_TEXT_RE =
  /(?:拍板|定稿|终版|签核|正式合同|合同|签署|审批结论|决策清单|signed|contract|final[\s_-]?prd|rfc[\s_-]?approved|(?:^|[^a-z])prd(?:$|[^a-z]))/i;

const PROPOSAL_DECK_RE =
  /(?:方案|汇报|演讲|宣讲|storyline|deck|pitch|proposal|blueprint|路线图|roadmap|客户方案|立项)/i;

const TECH_SPEC_BASENAME_RE = /^(?:design|agents|claude|architecture|spec|adr[-_].*)\.md$/i;
const TECH_SPEC_PATH_RE = /(?:^|\/)(?:docs\/design|docs\/tech|adr|specs?|architecture|rfc)(?:\/|$)/i;
const TECH_SPEC_TITLE_RE =
  /(?:架构|设计文档|技术规范|接口规范|协议|故障复盘|postmortem|tla\+|(?:^|[^a-z])spec(?:s|ification)?(?:$|[^a-z])|(?:^|[^a-z])adr(?:$|[^a-z])|design)/i;

const RESEARCH_REF_TITLE_RE =
  /(?:研报|调研|竞品|白皮书|论文|paper|benchmark|survey|whitepaper|analysis|研究)/i;

const OS_TEMP_ROOT_RE =
  /^(?:\/(?:private\/)?(?:var\/)?tmp\/|[a-z]:\/(?:windows\/temp|users\/[^/]+\/appdata\/local\/temp)\/)/i;

function normalizePath(uri: string): string {
  return String(uri || "").replace(/^file:\/\//i, "").replace(/\\/g, "/");
}

/** Strip leading OS temp roots (`/tmp/`, `/private/tmp/`, `/var/tmp/`) so POSIX temp mount roots never false-match `tmp/`. */
function stripOsTempRoot(normUri: string): string {
  return normUri.replace(OS_TEMP_ROOT_RE, "");
}

function extractBaseName(normUri: string): string {
  if (!normUri || /^(?:https?|feishu|conversation|git|mailto):/i.test(normUri)) {
    return "";
  }
  return basename(normUri);
}

/**
 * Deterministic L2 semantic `doc_class` classifier (strictly ordered first-match across 8 buckets).
 * Fallback returns `research_ref` at confidence `0.55` so L3 batch classification may refine it.
 */
export function classifyDocClassL2(input: DocClassInput): DocClassResult {
  const kind = String(input.kind || "");
  const category = String(input.category || "");
  const domain = String(input.domain || "");
  const normUri = normalizePath(input.uri);
  const pathForDraftCheck = stripOsTempRoot(normUri);
  const base = extractBaseName(normUri);
  const stem = base ? basename(base, extname(base)) : "";
  const title = String(input.title || "");
  const titleOrBase = base ? `${title} ${base}` : title;
  const pathOrTitle = `${normUri} ${title}`;

  // 1. draft_scratch (0.95)
  if (
    input.lifecycleStatus === "draft" ||
    DRAFT_PATH_RE.test(pathForDraftCheck) ||
    (base ? DRAFT_NAME_RE.test(base) || DRAFT_NAME_RE.test(stem) : DRAFT_NAME_RE.test(title))
  ) {
    return { docClass: "draft_scratch", confidence: 0.95, reason: "l2_rule:draft_scratch" };
  }

  // 2. code_pr (0.95)
  if (CODE_PR_KINDS.has(kind) || (base && CODE_PR_BASENAME_RE.test(base))) {
    return { docClass: "code_pr", confidence: 0.95, reason: "l2_rule:code_pr" };
  }

  // 3. comms_log (0.95)
  if (COMMS_LOG_KINDS.has(kind) || COMMS_LOG_RE.test(pathOrTitle)) {
    return { docClass: "comms_log", confidence: 0.95, reason: "l2_rule:comms_log" };
  }

  // 4. data_ledger (0.90)
  if (kind === "xlsx" || kind === "csv" || DATA_LEDGER_RE.test(titleOrBase)) {
    return { docClass: "data_ledger", confidence: 0.9, reason: "l2_rule:data_ledger" };
  }

  // 5. decision_final (0.85)
  if ((base && DECISION_BASENAME_RE.test(base)) || DECISION_TEXT_RE.test(titleOrBase)) {
    return { docClass: "decision_final", confidence: 0.85, reason: "l2_rule:decision_final" };
  }

  // 6. proposal_deck (0.85)
  if (kind === "pptx" || (DECK_COMPAT_KINDS.has(kind) && PROPOSAL_DECK_RE.test(titleOrBase))) {
    return { docClass: "proposal_deck", confidence: 0.85, reason: "l2_rule:proposal_deck" };
  }

  // 7. tech_spec (0.85)
  if (
    (base && TECH_SPEC_BASENAME_RE.test(base)) ||
    TECH_SPEC_PATH_RE.test(normUri) ||
    TECH_SPEC_TITLE_RE.test(title)
  ) {
    return { docClass: "tech_spec", confidence: 0.85, reason: "l2_rule:tech_spec" };
  }

  // 8. research_ref (0.85 explicit match, 0.55 fallback eligible for L3 refinement)
  if (domain === "ref:external" || category === "research_writing" || RESEARCH_REF_TITLE_RE.test(title)) {
    return { docClass: "research_ref", confidence: 0.85, reason: "l2_rule:research_ref" };
  }

  return { docClass: "research_ref", confidence: 0.55, reason: "l2_fallback:research_ref" };
}
