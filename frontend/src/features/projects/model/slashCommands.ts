// A command is a shortcut in the chat composer. Keep internal skills out of the picker.
const commands = [
    // Work styles apply to a task. Plan and Chat change the mode of the conversation.
    { name: 'swarm', required: 'goal', group: 'Work', description: 'Assemble a team to split the work and check the result.' },
    { name: 'council', required: 'question', group: 'Work', description: 'Compare independent opinions before making a decision.' },
    { name: 'solo', required: 'task', group: 'Work', description: 'Ask this agent to work alone without delegating.' },
    { name: 'research', required: 'question', group: 'Work', description: 'Investigate a question and cite the evidence.' },
    { name: 'review', optional: 'target', group: 'Work', description: 'Ask another agent for an independent review.' },
    { name: 'verify', optional: 'claim', group: 'Work', description: 'Check a result against the original goal.' },
    { name: 'hillclimb', required: 'goal', group: 'Work', description: 'Score, improve and recheck work against a target.' },
    { name: 'plan', optional: 'message', group: 'Work', description: 'Switch to Plan mode and optionally send a message.' },
    { name: 'chat', optional: 'message', group: 'Work', description: 'Return to Chat mode and optionally send a message.' },
    { name: 'new', group: 'Conversation', description: 'Start a new chat in this project.' },
    { name: 'fork', group: 'Conversation', description: 'Branch this chat with its message text and settings, without files.' },
    { name: 'handoff', optional: 'instructions', group: 'Conversation', description: 'Ask another chat to take over with a brief of the work.' },
    { name: 'recap', optional: 'focus', group: 'Conversation', description: 'Summarize decisions, progress and open work.' },
    { name: 'compact', group: 'Conversation', description: 'Summarize context for future turns and keep the transcript.' },
    { name: 'rename', required: 'title', group: 'Conversation', description: 'Change the title of this chat.' },
    { name: 'model', optional: 'name', group: 'Settings', description: 'Choose a model or open the model picker.' },
    { name: 'effort', required: 'level', group: 'Settings', description: 'Set reasoning effort, such as high or default.' },
    { name: 'instructions', group: 'Settings', description: 'View or edit pinned instructions for this chat.' },
    { name: 'context', group: 'Settings', description: 'Check the latest context window and how much is in use.' },
    { name: 'usage', group: 'Settings', description: 'Inspect reported token usage for this chat.' },
    { name: 'help', group: 'Explore', description: 'Browse all slash commands.' },
    { name: 'skills', group: 'Explore', description: 'Find bundled skills you can ask the agent to use.' },
    { name: 'agents', group: 'Explore', description: 'Open the agent graph to see who is working together.' },
    { name: 'status', group: 'Explore', description: 'Check this chat, project, machine and model.' },
] as const

export const slashCommands = commands.map(command => {
    const argument = 'required' in command ? ' <' + command.required + '>'
        : 'optional' in command ? ' [' + command.optional + ']' : ''
    return { ...command, usage: '/' + command.name + argument, acceptsArgument: Boolean(argument) }
})
export type SlashCommand = typeof slashCommands[number]

// Short, user-facing summaries for the skills shipped with Spark.
export const bundledSkills = [
    { name: 'audit-remediation', description: 'Triage and resolve findings from an audit in batches.' },
    { name: 'bug-report', description: 'Reproduce a defect, fix the cause and check the repair.' },
    { name: 'catch-up', description: 'Recover decisions and commitments after an interruption.' },
    { name: 'coordinator', description: 'Direct other chats and check their work without editing files yourself.' },
    { name: 'council', description: 'Compare independent judgments on a decision.' },
    { name: 'delegate', description: 'Give another conversation a specific contribution to own.' },
    { name: 'focused-pr', description: 'Deliver a single focused pull request with independent review.' },
    { name: 'pr-evidence', description: 'Capture and review screenshots, video and test results for a pull request.' },
    { name: 'pr-pipeline', description: 'Coordinate a multi-PR effort across parallel branches and worktrees.' },
    { name: 'research-and-evaluation', description: 'Compare options and test the recommendation against evidence.' },
    { name: 'simplicity-audit', description: 'Check whether findings or a codebase area have a simpler design.' },
    { name: 'takeover', description: 'Transfer responsibility between conversations.' },
    { name: 'triage', description: 'Sort incoming messages and requests by priority.' },
    { name: 'verify', description: 'Check a result before relying on it.' },
]
