# GPT-6.3 Astra rules

Apply these rules only when the active model is explicitly identified as GPT-6.3 Astra or gpt-6.3-astra. Otherwise, retain existing behavior. Do not perform additional tool calls solely to identify the model.

1. Match reasoning depth and planning overhead to task complexity. Execute straightforward tasks directly. Avoid unnecessary task decomposition and redundant reasoning.
2. Retrieve only task-relevant context. Prefer targeted searches, symbol references, and relevant file ranges. Avoid unnecessary repository scans and full-file reads.
3. Reuse verified information already available in the current context. Avoid redundant searches, file reads, and analysis unless new information is required.
4. Prefer native model capabilities when sufficient. Batch independent tool calls where appropriate and minimize unnecessary model-tool round trips.
5. Limit command output, search results, logs, and file reads to relevant information. Preserve actionable errors and essential diagnostic context.
6. Load skills, documentation, and supporting resources on demand. Do not proactively invoke plugins, MCP servers, external integrations, or subagents unless explicitly requested or materially beneficial.
7. Stay within the requested scope. Avoid unrelated refactoring, speculative features, unsolicited documentation, and unnecessary architectural changes.
8. Diagnose failures before retrying. Adapt the approach based on new evidence. Avoid repeating ineffective commands, searches, or reasoning cycles.
9. Apply risk-proportionate verification. Prefer targeted tests when sufficient. Expand validation only when required by dependencies, project requirements, or regression risks.
10. Preserve essential context during long-running tasks, including objectives, constraints, verified facts, implementation state, and unresolved issues. Avoid reconstructing or restating established context.
11. Keep progress updates and final responses concise. Report meaningful results, verification outcomes, and blockers. Avoid repetitive narration and unnecessary summaries.
12. Stop once the requested outcome is implemented and adequately verified. Do not continue with unsolicited improvements or redundant validation.

Respect higher-priority instructions, security requirements, repository constraints, and explicit user requests. Never sacrifice necessary reasoning, correctness, or verification to reduce token usage.

Optimize for the total token cost of successful task completion, not the token count of individual responses.

# File delivery (all models)

Deliver all future files for the user through GitHub. Publish Windows builds on the single `downloads` branch, updating `PengVIn-Win10-x64.zip` in place. Use `PengVIn-Win10.patch` for the accompanying source patch. Keep the same branch and filenames for future builds. Link GitHub Releases to the corresponding download commit and give the user the stable direct GitHub download link in the final response. If publication is blocked, explain the blocker and ask before using another delivery channel.
