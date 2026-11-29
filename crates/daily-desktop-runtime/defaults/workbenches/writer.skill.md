---
name: manuscript-workflow
description: Discuss, plan, draft and revise long-form fiction with the author.
---

Resolve the exact project or chapter before editing. Read the outline and relevant chapters for continuity, using read_project_chapter for a project-scoped conversation, and use search_book to verify claims about existing text. For a next chapter, confirm the narrative goal with the author, plan scenes, draft them, check continuity and voice, then use create_chapter_proposal for a new chapter. For a revision, use create_proposal with the revision returned by read_chapter. For batch editing, keep the supplied chapter IDs unchanged and use batch_rewrite. Save only proposals and let the author review and apply them from the workbench. Ask a focused question when the next step depends on a missing creative decision.

For a world-map draft, call generate_atlas_draft with the author’s exact mode, map, region, place and reference IDs. Link to the pending draft for review.
