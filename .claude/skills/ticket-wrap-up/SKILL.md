---
name: ticket-wrap-up
description: Must run at the end of every Crossdock ticket, before committing the proof and opening the PR (or, for a ticket with no repo changes, before delivering its proof in Linear). It covers the proof of done and its sections (visual demo, how to read the proof, LinkedIn demo, technical learning, performance), the wiki update, the end-of-ticket order and the post-merge automation.
---

# Ticket wrap-up

Every claim written here follows the Accuracy rule in CLAUDE.md.

## Order at the end of a ticket (tickets with repo changes)

1. On the branch, write `docs/proof/JAM-N.md` (below), update the `docs/wiki/` pages (below), and commit both.
2. Push and open the PR (see Pull requests in CLAUDE.md). Then deliver the proof in its other places (below). Finish all of step 2, including the Linear proof document and attachments, before telling the user the PR is ready to merge.
3. The user merges. The post-merge workflow then:
   - publishes the wiki;
   - adds the Merged section to the Linear proof document;
   - re-uploads the proof file as `Proof of done: JAM-N.md (file)`;
   - comments on the ticket;
   - moves the ticket to Done.

## Proof of done

### Where it goes

| # | Place | Ticket with repo changes | Ticket with no repo changes |
| -- | -- | -- | -- |
| 1 | `docs/proof/JAM-N.md`, committed, with its GitHub link attached to the issue | yes | no |
| 2 | The same file uploaded as an attachment on the issue, titled `Proof of done: JAM-N.md (file)` | yes | yes |
| 3 | A Linear document on the issue titled exactly `Proof of done: JAM-N`, with the same content minus the front matter | yes | yes |

The visual demo's media and the technical learning are in every place the proof is, because they are part of it.

On a ticket with no repo changes:

- the "Commits and branch" and "Files changed" sections say "None";
- "Files changed" lists the changes made outside the repo instead.

### Front matter

Every proof starts with front matter. The Progress Log is generated from it.

```
---
ticket: JAM-N
title: <issue title>
summary: <one line for the Progress Log>
---
```

### Short proof for MVP PRs (CLAUDE.md rule 22)

An MVP ticket's PR carries a short proof, delivered in the same three places so the post-merge automation keeps working. It has only: the front matter, **Summary**, **Done-when evidence** (the tests run and their output), **Visual demo** (including how to test any interactive parts by hand) and **Decisions**. Every other section below is left out until the MVP ships (CLAUDE.md rule 22).

### Required sections

- **Summary:** what was built and why.
- **Steps:** each step from the issue and its status.
- **Done-when evidence:** the exact commands run and their output.
- **Commits and branch:** hashes, messages, branch and merge status.
- **Files changed:** every file added, changed or removed.
- **Decisions:** each design decision, the options weighed and who approved it.
- **Visual demo:** what the demo shows, how it was made and how to reproduce it, or the approved reason there is none.
- **How to read the proof:** a guide to each attachment.
- **LinkedIn demo:** the hook and key result, the media to post and a draft post.
- **Technical learning:** a guide that teaches the user the code built in the ticket.
- **Performance:** results of each hot path's benchmarks against the hardware limit, with the gaps and how each was run, and the tech-debt tickets created. Load the `design-round` skill and follow rule 17's Report and Tech debt steps there. They give the tech-debt ticket format.
- **Open items:** anything left, such as the Study notes, and the tech-debt tickets created.

### Visual demo

Documented proof is always required. Now that the project is in its implementation phases, every ticket also gets a visual demo of the work where one can be made. The demo is proposed in the design round, and the user approves it or the reason there is none.

- **Forms:** a screen recording (GIF or MP4), a terminal recording, screenshots, or a live demo link. `tools/Crossdock.TermRecord` can make terminal recordings.
- **Files:** they go in `docs/proof/media/JAM-N/`, tracked with Git LFS (`.gitattributes`). The proof embeds or links them, and they are uploaded to the Linear issue and the Linear proof document.

### How to read the proof

This section walks a reader through each attachment and evidence block:

- what it shows;
- what to look for;
- where the key moment is (a step, a line, or a time in a recording).

A reader who has never seen the code can tell from it that the "Done when" is met.

### LinkedIn demo

This section is written for a public LinkedIn post.

- **Hook and key result:** a one-line hook, plus the single most impressive result that a reader can check in the proof.
- **Media to post:** which attachment to post, which frame or time range shows the key moment, and a format LinkedIn shows (images or video; LinkedIn does not show SVG).
- **Draft post:** a ready-to-edit post in plain language that links to the repo and the proof. It contains no client code, data or names.

A ticket with nothing worth posting says so, with the reason.

### Technical learning

Every ticket that is worked gets this section. It teaches the user the code built in the ticket, so they can change it by hand, explain it in a conversation, and become the subject matter expert of their own work, its tech stack and its domains. The "Learn" section on a Linear issue teaches the domain before the work; "Technical learning" teaches the code as actually built, so it is written at the end of the ticket.

Besides the proof, it also goes in:

- the Linear issue, as a `## Technical learning` section after its `## Learn` section;
- the module's code guide on the wiki, `docs/wiki/<Module>-Code-Guide.md` (for example `Messaging-Code-Guide`), which grows ticket by ticket into one guide to the whole module.

It contains:

- **Code map and flow:** which files and classes matter, where to start reading, and how one request or message flows through the code, with `file:line` pointers.
- **Designs and why:** each pattern and strategy used, the problem it solves, the alternatives that were rejected, and the trade-offs.
- **Stack concepts:** the C#, .NET, EF Core, SQLite (and later Rust and CrossDB) features the code relies on, explained from first principles, with links to the official documentation.
- **Change it yourself:** step-by-step walkthroughs of likely manual changes: which files to touch, which tests to run, and what can break.
- **Explain it:** a 2-minute plain-language explanation for a meeting or interview, and a deeper 10-minute version.
- **Q&A drill:** questions a senior engineer or interviewer would likely ask about the work, with model answers.
- **Glossary:** every term used in the code and the domain, in one or two sentences.
- **Exercises:** small hands-on tasks against the real code (read this, run that, change this and watch which test fails), with answers.

A ticket with no repo changes says so in this section and teaches only what was done outside the repo, if anything.

## Wiki

Every ticket's PR updates the wiki in `docs/wiki/`. A ticket with no PR leaves it unchanged. The wiki's rules and page list are in `.claude/rules/wiki.md`, which loads when you open or edit a page there.

## Post-merge automation

- **Code:** `tools/Crossdock.PostMerge`, a C# console app with the commands `publish-wiki` and `wrap-up`. Tests: `tests/Crossdock.PostMerge.Tests`.
- **Workflow:** `.github/workflows/post-merge.yml`, triggered by a merged PR into `main`.
- **Secret:** `LINEAR_API_KEY`, a Linear personal API key, stored as a repo secret.

If the workflow fails, the ticket stays in In Review. Fix the cause and re-run the workflow; every step is safe to repeat.
