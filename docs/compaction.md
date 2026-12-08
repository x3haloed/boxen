# Context management and compaction

Boxen's built-in inference runtime (`src/context.rs`) provides selectable context management so long-lived residents and threads can stay within finite context windows without destroying provenance or overwriting a resident's original voice.

## Core invariants

- **Optional summary-free (`verbatim`) mode:** Compaction must work without a summarization pass. A resident running under `verbatim` policy must never silently fall back to a summarizer on overflow.
- **Original voice & authorship separation:** Original conversation history in the run journal is immutable and attributable independently of any prompt projection or summary. A summary or helper-generated note never replaces original history and never masquerades as the resident's own past words.
- **Retention, inclusion, retrievability, and recall are distinct claims:** Storing exact history, projecting it into the next provider input, exposing a retrieval tool (`boxen_history`), and having a model notice or act on a recalled qualification are four separate properties—none implies the next.
- **Independent of communication mode:** Context policy applies to built-in inference continuity without altering mailbox vs. ephemeral request/response semantics.
- **Managed runtimes stay native:** Codex, Claude Code, and Antigravity retain ownership of their own context windows and compaction pipelines.

## Projection, masking, and recall design

- **Mask older tool outputs before dropping conversation:** Older bulky tool results are masked into compact placeholders before recent exchanges or prose are cut, batching age-based masking within the context budget to protect provider prompt-prefix cache stability.
- **Fresh recall stays readable:** Producer-paginated history replies (`boxen_history`) remain unmasked in their first workload input so bounded recall results are not age-masked before the model can actually consume them.
- **Chronological source bundles & shortage visibility:** Pinned source spans retain chronological provenance and declared coverage. When budget limits force omissions or pinned shortages, Boxen surfaces explicit coverage/shortage notices rather than silently dropping context.
- **Optional reviewed notes, never a gate:** Drafted notes stay outside accepted continuity until explicitly reviewed against source, and review is never a prerequisite for continuing execution—availability under a summary-free fallback always takes priority.
- **Separate durable objects:** Identity/memory (`boxen_continuity`), optional personal notes/knowledge bases, and exact conversation archives serve distinct roles; none substitutes for the others.

## Empirical background

Three external findings informed this design (results are task/model-specific and motivate measurement beyond compression ratio):

- **Observation masking** can match model-written summaries on solve rate at lower cost by hiding older tool observations while keeping reasoning/actions, though masking alone cannot bound an indefinite conversation ([arXiv:2508.21433](https://arxiv.org/html/2508.21433v3)).
- **Verbatim transparency with declared omissions** preserves original phrasing and commitment fidelity better than opaque rewriting in many cases, though finite budgets still eventually cut prose and frontier models vary in whether they recover omitted context ([arXiv:2610.20116](https://arxiv.org/html/2610.20116v1)).
- **Append-only addressable observation stores** allow exact lookup by stable ID without re-executing tools, while demonstrating that archive retrievability and model attention remain separate concerns ([arXiv:2607.25066](https://arxiv.org/html/2607.25066v1)).

Across existing runtimes (Codex native context compaction, Pi verbatim trees, OpenCode/Vercel message pruning, Claude context editing), the key lesson for Boxen is that a plausible-looking rewrite that drops a nuance or qualification is worse for a long-lived resident than an explicit, recoverable omission.

Managed runtimes expose `boxen_conversation` on the current run's Boxen connection. Anonymous threads and residents can page or search their own journaled conversation, including original text captured by imports. It uses the calling run's canonical thread and remains available after native compaction or a conversation move. It returns retained text from the conversation; native content Boxen never captured stays outside that history.


For a resident, the same conversation view includes its own accepted mailbox correspondence alongside retained words from its runs. Mail rows identify the sender and distinguish incoming mail, outgoing mail, and running delivery status. Private narration has its own label and has no recipient. Native author names and known Boxen names accompany retained addresses, with unknown names left unspecified.
