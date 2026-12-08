---
name: design-round
description: Must run at the start of every Crossdock ticket's design round, before asking the user any design question. It also runs before each epic's first ticket (epic stack prediction) and for every spike. It holds rule 17's performance steps (Design, Measure, Limit, Report, Tech debt, Invent, Stack check, Epic stack prediction) and rule 18's spike procedure.
---

# Design round

CLAUDE.md's Design decisions section still applies to every step here:

- Ask follow-up questions before every design decision.
- Ignore effort.
- Record each decision, and who approved it, in the proof's Decisions section.

Every claim follows the Accuracy rule in CLAUDE.md.

## What every design round asks

1. The ticket's design questions (naming, layout, libraries, patterns, data model, formats, wording, process).
2. Rule 17's performance questions (below).
3. The visual demo. Propose it with the design questions, or say why none is possible (for example a docs-only or Linear-only ticket). The user approves either way.
4. Any library, package, crate or tool. Read `docs/allowed-dependencies.md` before proposing one (rule 12).
5. Whether the ticket touches a component on the spike list (`docs/spikes/README.md`). If it does, no design is adopted until its spike has run (rule 18).

## Rule 17: Performance is a feature

For what each ticket builds, Crossdock aims to be measurably faster than the fastest product on the market, and as close as possible to the hardware's limit.

- **Design:** every ticket's design round asks performance questions: targets, data layout, allocations, I/O and fsync, concurrency, batching. The agent proposes the fastest comparable product(s) and the workload, citing why they are the fastest. The user approves.
- **Measure:** in the ticket, every hot path has a benchmark of our code and its hardware limit (see Limit).
  - Comparisons with the fastest product are run on the same machine and workload, as a test-only tool that never ships. Each tool needs the user's approval to add to rule 12's list (`docs/allowed-dependencies.md`) and to download.
  - These comparisons are done in tech-debt tickets, or in the spike for components on the spike list (rule 18). Never in the feature ticket.
  - Published figures are context, never proof of "faster".
- **Limit:** each hot path names the hardware limit that bounds it (for example fsync latency, or memory or disk bandwidth), measured on the same machine, and the gap to it. Nothing beats a true physical limit; the goal is to close the gap.
- **Report:** the proof's "Performance" section gives our results, the limit, the gaps and how each was run. A regression against the last numbers of the same benchmark is flagged. A ticket with no hot path says why.
- **Tech debt:** each of these gets its own Linear ticket:
  - every competitor comparison not yet run;
  - every design or "Invent" idea that could close a gap;
  - every gap to a competitor.

  Each ticket has the labels "Tech debt" and "Performance", parent = the epic, a "related" link to the source ticket, and the title "<EPIC> perf: <idea>". Its description gives the finding, the evidence, the expected gain (marked "not verified" until measured, or "unknown") and a rule 17 step. These tickets are created at the end of the ticket that found them, listed in its proof's Open items, and worked by a parallel session beside feature development.
- **Invent:** do not stop at the fastest existing library or technique. The design round also considers hand-written new algorithms, data layouts or kernels that could surpass the state of the art. They are proposed alongside the existing options and measured against the same rivals.
- **Stack check:** every design round also asks whether the language and runtime cap the performance the ticket needs, citing measurements or sources. Examples: C# on .NET, or Rust for CrossDB (compiler, JIT or AOT, garbage collector, memory layout control, SIMD and intrinsics, unsafe code, system call access).
  - We build our own database and libraries, so the language is the stack choice that matters.
  - If another language would reach a result the current one can't, the agent says so at once, with the evidence and what a change would cost, and the user decides. A change gets its own ticket.
- **Epic stack prediction:** every epic gets its own language and runtime prediction from its goals, because what suits one epic (for example Messaging) may not suit another (Observability, CrossDB).
  - It names the epic's hardest performance targets, predicts whether the current language reaches them (with measurements or sources), and compares the alternatives and their cost.
  - It is done before the epic's first ticket starts. The user decides.
  - The result is recorded in the epic's Linear description and in the stack review.

## Rule 18: Spike procedure

A spike is its own Linear ticket, with the epic as parent. It is not a feature ticket, so it is where rule 17's competitor comparison runs for its component. Its proof is `docs/proof/JAM-N.md` as usual. Its report is `docs/spikes/<name>.md`, linked from the proof's Performance section and indexed in `docs/spikes/README.md`.

1. **Baseline.** Name the fastest existing product or library for the component, and cite why it is the fastest (rule 17, Design).
   - The user approves it, and approves adding it to rule 12's list as a test-only tool before it is downloaded.
   - Benchmark it and the proven design on the same machine and workload. Where rule 12's allowed platform provides the component (the .NET shared framework, EF Core), benchmark the platform's implementation too. The workload is never client data. It is either:
     - data from the Simulation module, regenerated from a recorded seed and generator version; or
     - a public dataset on rule 12's list, kept in `benchmarks/data/` in Git LFS (add the LFS pattern to `.gitattributes` with the first dataset), with its checksum and licence recorded in `benchmarks/data/README.md`.
   - Record throughput, p99 latency, memory, and the hardware limit and the gap to it (rule 17, Limit).
2. **Assumptions.** List what the baseline assumes (general inputs, exact results, single-threaded, no precomputation, and so on), and which of these are false or unneeded for our workload.
3. **Candidates.** Propose at least three new designs that exploit those differences.
   - At least one is speculative, with no published precedent found. Label it a conjecture, give a confidence level, state the cheapest test that would falsify it, and mark it "not verified" (Accuracy rule).
   - Never drop an idea only because it is unresearched.
4. **Bounds.** For every performance bound cited, cite its source, state the assumptions it is proven under, and say whether our workload steps outside them.
5. **Prototype** the top candidates behind the same interface as the proven design. Verify each with differential tests against the proven design, then benchmark all of them in the same run.
6. **Report** in `docs/spikes/<name>.md`:
   - a table of measured numbers;
   - what won, what failed and why;
   - the prior-art search (queries, sources, findings);
   - which rule 19 conditions are met, where rule 19 applies;
   - a recommendation, using the decision rule in CLAUDE.md rule 18.
