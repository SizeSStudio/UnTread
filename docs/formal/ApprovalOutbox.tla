--------------------------- MODULE ApprovalOutbox ---------------------------
(*
 * Formal TLA+ Specification of Approval <-> Redraft <-> Decide <-> Outbox Lifecycle
 * Models: hub/src/approvals.ts + hub/src/triage/triage.ts + hub/src/outbox.ts
 *
 * BugMode values:
 *   "fixed" : Fix enabled (redraft_of checks parent card still 'pending' + drops stale redraft inbox)
 *   "bug10" : requestRedraft leaves card1 pending; user approves/sends card1 while redraft runs;
 *             redraft calls submitApproval -> creates duplicate pending send card2 for already-sent trigger!
 *)
EXTENDS Naturals, TLC

CONSTANT BugMode

VARIABLES
  card1,          \* "pending" | "approved" | "rejected" | "invalidated" | "superseded" | "expired"
  card2,          \* "none" | "pending" | "approved" | "rejected"
  redraftJob,     \* "none" | "queued" | "running" | "done" | "dropped"
  outbox1,        \* "none" | "queued" | "sending" | "sent" | "failed"
  outbox2,        \* "none" | "queued" | "sent"
  sentCount       \* 0..2 (total messages actually delivered for the SAME trigger_msg_id!)

vars == <<card1, card2, redraftJob, outbox1, outbox2, sentCount>>

TypeOK ==
  /\ card1 \in {"pending", "approved", "rejected", "invalidated", "superseded", "expired"}
  /\ card2 \in {"none", "pending", "approved", "rejected"}
  /\ redraftJob \in {"none", "queued", "running", "done", "dropped"}
  /\ outbox1 \in {"none", "queued", "sending", "sent", "failed"}
  /\ outbox2 \in {"none", "queued", "sent"}
  /\ sentCount \in 0..2

Init ==
  /\ card1 = "pending"
  /\ card2 = "none"
  /\ redraftJob = "none"
  /\ outbox1 = "none"
  /\ outbox2 = "none"
  /\ sentCount = 0

\* User asks for redraft on pending card1 (approvals.ts:507)
RequestRedraft ==
  /\ card1 = "pending"
  /\ redraftJob = "none"
  /\ redraftJob' = "queued"
  /\ UNCHANGED <<card1, card2, outbox1, outbox2, sentCount>>

\* Triage/lane starts running the redraft (triage.ts:382)
StartRedraft ==
  /\ redraftJob = "queued"
  /\ card1 = "pending"
  /\ redraftJob' = "running"
  /\ UNCHANGED <<card1, card2, outbox1, outbox2, sentCount>>

\* User approves card1 (approvals.ts:387)
ApproveCard1 ==
  /\ card1 = "pending"
  /\ card1' = "approved"
  /\ outbox1' = "queued"
  /\ IF BugMode = "fixed" /\ redraftJob = "queued"
     THEN redraftJob' = "dropped"
     ELSE UNCHANGED redraftJob
  /\ UNCHANGED <<card2, outbox2, sentCount>>

\* User rejects or owner replies in chat invalidating card1
CloseCard1NoSend ==
  /\ card1 = "pending"
  /\ card1' \in {"rejected", "invalidated", "expired"}
  /\ IF BugMode = "fixed" /\ redraftJob = "queued"
     THEN redraftJob' = "dropped"
     ELSE UNCHANGED redraftJob
  /\ UNCHANGED <<card2, outbox1, outbox2, sentCount>>

\* Redraft finishes and calls submitApproval (triage.ts:450 -> approvals.ts:285)
RedraftSubmit ==
  /\ redraftJob = "running"
  /\ redraftJob' = "done"
  /\ IF BugMode = "bug10"
     THEN \* Buggy: unconditionally inserts card2; only supersedes card1 if card1 is still 'pending'!
       /\ card2' = "pending"
       /\ card1' = IF card1 = "pending" THEN "superseded" ELSE card1
     ELSE \* Fixed: redraft_of = card1 checked inside submitApproval tx; if card1 # 'pending', abort cleanly!
       IF card1 = "pending"
       THEN /\ card2' = "pending"
            /\ card1' = "superseded"
       ELSE UNCHANGED <<card1, card2>>
  /\ UNCHANGED <<outbox1, outbox2, sentCount>>

\* User approves card2 if it exists and is pending
ApproveCard2 ==
  /\ card2 = "pending"
  /\ card2' = "approved"
  /\ outbox2' = "queued"
  /\ UNCHANGED <<card1, redraftJob, outbox1, sentCount>>

\* User rejects card2 if it exists and is pending
CloseCard2NoSend ==
  /\ card2 = "pending"
  /\ card2' = "rejected"
  /\ UNCHANGED <<card1, redraftJob, outbox1, outbox2, sentCount>>

\* Outbox delivers outbox1 (idempotent across crash/recover via idem_key)
Outbox1StartSend ==
  /\ outbox1 = "queued"
  /\ outbox1' = "sending"
  /\ UNCHANGED <<card1, card2, redraftJob, outbox2, sentCount>>

Outbox1CrashRecover ==
  /\ outbox1 = "sending"
  /\ outbox1' = "queued"
  /\ UNCHANGED <<card1, card2, redraftJob, outbox2, sentCount>>

Outbox1Deliver ==
  /\ outbox1 = "sending"
  /\ outbox1' = "sent"
  /\ sentCount' = sentCount + 1
  /\ UNCHANGED <<card1, card2, redraftJob, outbox2>>

Outbox1FailAndRetry ==
  /\ outbox1 = "sending"
  /\ outbox1' = "failed"
  /\ UNCHANGED <<card1, card2, redraftJob, outbox2, sentCount>>

RetryApprovedCard1 ==
  /\ card1 = "approved"
  /\ outbox1 = "failed"
  /\ outbox1' = "queued"
  /\ UNCHANGED <<card1, card2, redraftJob, outbox2, sentCount>>

Outbox2Deliver ==
  /\ outbox2 = "queued"
  /\ outbox2' = "sent"
  /\ sentCount' = sentCount + 1
  /\ UNCHANGED <<card1, card2, redraftJob, outbox1>>

\* Genuine intended terminal state: all cards decided/closed, redraft settled, approved outboxes sent
Terminated ==
  /\ card1 # "pending"
  /\ card2 # "pending"
  /\ redraftJob \in {"none", "done", "dropped"}
  /\ outbox1 \in {"none", "sent"}
  /\ outbox2 \in {"none", "sent"}
  /\ UNCHANGED vars

Next ==
  \/ RequestRedraft
  \/ StartRedraft
  \/ ApproveCard1
  \/ CloseCard1NoSend
  \/ RedraftSubmit
  \/ ApproveCard2
  \/ CloseCard2NoSend
  \/ Outbox1StartSend
  \/ Outbox1CrashRecover
  \/ Outbox1Deliver
  \/ Outbox1FailAndRetry
  \/ RetryApprovedCard1
  \/ Outbox2Deliver
  \/ Terminated

Fairness ==
  /\ WF_vars(StartRedraft)
  /\ WF_vars(RedraftSubmit)
  /\ WF_vars(Outbox1StartSend)
  /\ WF_vars(RetryApprovedCard1)
  /\ SF_vars(Outbox1Deliver)
  /\ WF_vars(Outbox2Deliver)

Spec == Init /\ [][Next]_vars /\ Fairness

\* ── Safety Invariants ───────────────────────────────────────────────────────
\* At most ONE message may EVER be sent in the user's name for the same trigger message!
Inv_AtMostOnceSendPerTrigger ==
  sentCount <= 1

\* Never spawn a pending redraft card after the original card was already decided/closed!
Inv_NoRedraftAfterClose ==
  (card1 \in {"approved", "rejected", "invalidated", "expired"}) => (card2 = "none")

\* Only an approved card can produce an outbox send!
Inv_OnlyApprovedSends ==
  /\ (outbox1 # "none") => (card1 = "approved")
  /\ (outbox2 # "none") => (card2 = "approved")

Safety ==
  /\ TypeOK
  /\ Inv_AtMostOnceSendPerTrigger
  /\ Inv_NoRedraftAfterClose
  /\ Inv_OnlyApprovedSends

\* ── Temporal Liveness ───────────────────────────────────────────────────────
\* Any queued/running redraft eventually settles (done or dropped), and every approved outbox eventually delivers.
Liveness_RedraftAndOutboxSettle ==
  /\ []((redraftJob \in {"queued", "running"}) => <>(redraftJob \in {"done", "dropped"}))
  /\ []((outbox1 = "queued") => <>(outbox1 = "sent"))
  /\ []((outbox2 = "queued") => <>(outbox2 = "sent"))

=============================================================================
