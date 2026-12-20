# Chat commands

Start a message with `/` in Spark Desktop or the web app. Type a few letters to narrow the list, or use the **Slash commands** button. Try `/re` to find research, review, recap and rename.

- Click or tap an option to insert it. On a keyboard, use ↑ and ↓ to choose, then Tab to insert.
- Enter completes a partial name. Once the command and any required text are ready, press Enter or tap Send to run it. Shift+Enter adds a line.
- Escape or a tap outside the list dismisses suggestions and keeps the draft. Use the slash button to reopen suggestions.
- Only a command at the start of a message counts. Paths such as `/new/gallery` and unknown commands stay ordinary chat text.

In the tables, `<text>` is required and `[text]` is optional. Leave out the brackets.

## Work

These commands send a turn to the active agent. Spark keeps the command visible in the transcript and gives the agent instructions for this task. The agent still follows the current permissions and mode. Results depend on the model and the tools available. Commands that recruit other chats can use multiple models and their quotas.

| Command | What the agent is asked to do |
| --- | --- |
| `/swarm <goal>` | Split work among Spark conversations, coordinate their assignments, arrange an independent check and integrate the result. |
| `/council <question>` | Ask at least two peers for independent opinions, check disagreements and recommend a decision. |
| `/solo <task>` | Work alone and flag any independent checks left undone. |
| `/research <question>` | Investigate without changing the project, cite primary evidence and flag uncertainty. |
| `/review [target]` | Get an independent review of the target or current work and report findings without making fixes. |
| `/verify [claim]` | Check the claim or latest reported result against the original goal and direct evidence. |
| `/hillclimb <goal>` | Score a baseline, improve it and recheck with the same criteria. Stop at the target, when progress stalls or at the round limit. The default limit is three rounds. |

```text
/swarm Find why the settings page is slow, fix it and check it in a browser.
/council Should we store board search tokens in SQLite or keep scanning for now?
/hillclimb Make the first-run experience score at least 9/10 for clarity on a phone.
```

The two mode commands change this chat until you switch again. Include an ordinary message to send it in that mode right away. To use another slash command, switch modes first and send the command separately.

| Command | What changes |
| --- | --- |
| `/plan [message]` | Switch to Plan mode if the provider supports it. |
| `/chat [message]` | Return to Chat mode. |

## Conversation

| Command | What happens |
| --- | --- |
| `/new` | Start a blank chat in this project. Spark saves it on the first message or settings change. |
| `/fork` | Open an independent copy of an idle chat in the same project. The original stays intact. |
| `/handoff [instructions]` | Ask the agent to brief a new or named Spark conversation, transfer the remaining work and report its handle. |
| `/recap [focus]` | Ask for a summary of decisions, progress, commitments and next steps. |
| `/compact` | Ask the model for a checkpoint that future turns use in place of the earlier history. The full transcript stays visible. |
| `/rename <title>` | Set a title that automatic naming will leave alone. Use one line of up to 160 characters. |

Use `/recap` when **you** need to catch up. Use `/compact` when **the model** needs less context. Wait for a completed reply and an idle chat, then send `/compact` without attachments.

Spark uses a fresh session to summarize the saved messages since the last checkpoint, including messages from earlier providers. If there is no checkpoint, it starts at the beginning. The history must fit the provider's input limit. If compaction fails or you interrupt it, the previous history stays in use. After success, the next turn starts a new provider session with the summary. Check it for missing details before continuing.

After compaction, `/context` shows the checkpoint until the next turn. If Spark needs to start a fresh ACP session later, its replay limit can exclude older messages, including a checkpoint. Spark refuses `/compact` if it would have to omit part of the history being summarized.

A fork gets a fresh handle, completed message text, model settings, chat mode and pinned instructions. The full copied transcript stays visible and the model starts from the latest checkpoint if there is one. A fork marks omitted attachments by name. Files, provider sessions, tool calls, requests and triggers stay with the original. Send or remove draft attachments before using `/fork` or `/new`.

```text
/recap Which decisions are still waiting on me?
/handoff Ask a fresh chat to finish the report using the sources we picked.
/rename Spring exhibition budget
```

## Settings

| Command | What happens |
| --- | --- |
| `/model [name]` | Open the picker or select a matching model by ID, display name or `provider/model`. |
| `/effort <level>` | Choose a supported reasoning level such as `high`. Use `default` to clear the override. |
| `/instructions` | Edit instructions pinned to this chat. Save with Ctrl+Enter or ⌘+Enter. Escape closes the editor and keeps your draft in the open chat. |
| `/context` | See the latest reported context window and occupancy, when available. |
| `/usage` | See reported token counts and provider plan limits. Spark labels partial history and keeps cumulative provider totals separate from per-turn counts. |

Setting effort on an inherited model pins that model to the chat. Ambiguous model names and unsupported levels produce an error and leave the draft intact. The local owner can use `/instructions`, `/rename` and `/fork` on saved chats on this machine.

## Explore

| Command | What opens |
| --- | --- |
| `/help` | The full command picker. |
| `/skills` | The bundled skill list. Ask for one by name in an ordinary message, for example “Use the bug-report skill to investigate this failure.” |
| `/agents` | The agent graph, focused on the current chat when available. |
| `/status` | Chat handle, activity, project, machine, mode and model details. |

Settings and Explore commands run without sending a model turn. For agent-to-agent messages, requests and automation, see the [Spark CLI guide](../crates/spark-assets/assets/guides/spark-operations.md). For saved configuration, see [Persisted settings](configuration.md).
