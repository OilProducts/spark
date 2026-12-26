import { type ReactNode, useEffect, useState, useSyncExternalStore } from "react"
import { flushSync } from "react-dom"
import { ChevronDown, ChevronRight, Pin, Plus, Settings, Trash2 } from "lucide-react"

import { useAttentionItems } from "@/app/useAttention"
import { useStore } from "@/store"
import { cn } from "@/lib/utils"

import type { ProjectConversationSummary } from "../model/types"
import { plainPreview } from "../model/conversationState"
import { chatStatus, markChatRead, readChatReadState, subscribeChatReadState, type ChatStatus } from "../model/chatReadState"
import { completePreferenceInteraction } from "@/features/settings/services/clientPreferences"
import { updateProjectStateValidated } from "@/lib/api/workspaceApi"
import { chatProjectKey, groupAgents, groupChatsByProject, isFolderMissing, projectLabel } from "../model/projectChoices"
import { InlineError } from "@/components/app/inline-error"
import { SidePanelRow } from "@/components/app/side-panel-row"
import { Button } from "@/components/ui/button"
import {
    Empty,
    EmptyDescription,
    EmptyHeader,
} from "@/components/ui/empty"

/** How many recent chats a project shows before its "more" link. */
export const RECENT_CHATS_PER_PROJECT = 5
const RECENT_AGENTS = 4
const MORE_CHATS = 20
const FIRST_PAGE = RECENT_CHATS_PER_PROJECT + MORE_CHATS
type ChatListExpansion = { limit: number; query: string }

type ProjectsSidebarProps = {
    activeProjectPath: string | null
    activeConversationId: string | null
    conversationSummariesByProjectPath: Record<string, ProjectConversationSummary[]>
    conversationSummariesStatusByProjectPath: Record<string, 'idle' | 'loading' | 'ready' | 'error'>
    pendingDeleteConversationId: string | null
    onCreateConversationThread: (projectPath: string) => void | Promise<void>
    onSelectConversationThread: (projectPath: string, conversationId: string) => void
    onDeleteConversationThread: (projectPath: string, conversationId: string, title: string) => void | Promise<void>
    formatConversationAgeShort: (value: string) => string
    /** The project list couldn't load (the chat area says why); it keeps retrying. */
    loadFailed?: boolean
}

// A chat row's status: a dot in the indent before its title, and words on its second line when it is busy or waits on you.
const STATUS_DOT: Record<ChatStatus, string | null> = {
    'needs-you': "bg-warning",
    working: "bg-info animate-pulse",
    unread: "bg-info",
    read: null,
}

function subscribeVisibility(listener: () => void) {
    document.addEventListener("visibilitychange", listener)
    return () => document.removeEventListener("visibilitychange", listener)
}

const iconButtonClassName = "flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
// A project row's actions show on hover or focus, and always on touch screens, which cannot hover.
const rowActionClassName = cn(iconButtonClassName, "opacity-0 transition-opacity focus-visible:opacity-100 group-hover/project:opacity-100 group-focus-within/project:opacity-100 pointer-coarse:opacity-100")

/** Chats grouped by project: collapsible project rows, thread rows underneath, a quiet "N more". */
export function ProjectsSidebar({
    activeProjectPath,
    activeConversationId,
    conversationSummariesByProjectPath,
    conversationSummariesStatusByProjectPath,
    pendingDeleteConversationId,
    onCreateConversationThread,
    onSelectConversationThread,
    onDeleteConversationThread,
    formatConversationAgeShort,
    loadFailed,
}: ProjectsSidebarProps) {
    const projectRegistry = useStore((state) => state.projectRegistry)
    const projectPagePath = useStore((state) => state.projectPagePath)
    const openProjectPage = useStore((state) => state.openProjectPage)
    // Home starts open; the open chat's project opens whenever another chat is shown, and stays as you leave it.
    const [expandedByPath, setExpandedByPath] = useState<Record<string, boolean>>({})
    const [moreByPath, setMoreByPath] = useState<Record<string, ChatListExpansion | undefined>>({})
    useEffect(() => {
        if (activeProjectPath) {
            setExpandedByPath((current) => current[activeProjectPath] ? current : { ...current, [activeProjectPath]: true })
        }
    }, [activeProjectPath, activeConversationId])
    const order = useStore((state) => state.chatProjectOrder)
    const groups = groupChatsByProject(projectRegistry, conversationSummariesByProjectPath, order)
    const [dragging, setDragging] = useState<string | null>(null)
    const [dropTarget, setDropTarget] = useState<string | null>(null)
    const [pinError, setPinError] = useState<string | null>(null)
    async function togglePin(path: string) {
        setPinError(null)
        try {
            const saved = await updateProjectStateValidated({ project_path: path, is_favorite: !projectRegistry[path].isFavorite })
            const state = useStore.getState()
            const current = state.projectRegistry[path]
            if (current && current.isFavorite !== saved.is_favorite) state.toggleProjectFavorite(path)
        } catch {
            setPinError(`Couldn’t save the pin for ${projectLabel(projectRegistry, path)}.`)
        }
    }

    function moveProject(path: string, targetIndex: number) {
        const from = groups.findIndex(({ project }) => project.directoryPath === path)
        const source = groups[from]?.project
        const target = groups[targetIndex]?.project
        if (!source || !target || source.isDefault || target.isDefault || source.isFavorite !== target.isFavorite || from === targetIndex) return
        const keys = groups.map(({ project }) => chatProjectKey(project))
        keys.splice(from, 1)
        keys.splice(targetIndex, 0, chatProjectKey(source))
        useStore.setState({ chatProjectOrder: keys })
        completePreferenceInteraction({ chat_project_order: keys })
    }

    // The open chat is read while it is on screen: the Chats view is showing in a visible tab.
    // ponytail: on a phone the list can show while a chat stays open; that chat still counts as seen.
    const viewMode = useStore((state) => state.viewMode)
    const pageVisible = useSyncExternalStore(subscribeVisibility, () => document.visibilityState === "visible")
    const readState = useSyncExternalStore(subscribeChatReadState, readChatReadState)
    const requests = new Set(useAttentionItems()?.filter(item => item.kind === 'user_request').map(item => item.conversation_id))
    const needsAttention = (chat: ProjectConversationSummary) => Boolean(chat.needs_attention) || requests.has(chat.conversation_id)
    const activeSummary = activeProjectPath && activeConversationId
        ? conversationSummariesByProjectPath[activeProjectPath]?.find((chat) => chat.conversation_id === activeConversationId)
        : undefined
    const chatOnScreen = pageVisible && viewMode === "home" && !projectPagePath
    useEffect(() => {
        if (chatOnScreen && activeSummary) markChatRead(activeSummary.conversation_id, activeSummary.revision)
    }, [chatOnScreen, activeSummary])

    return (
        <ul data-testid="project-thread-list" aria-label="Chats by project" className="flex flex-col gap-1.5">
            {pinError && <li><InlineError dense>{pinError}</InlineError></li>}
            {groups.length === 0 && loadFailed ? (
                <li><InlineError dense>Couldn’t load projects. Spark keeps trying.</InlineError></li>
            ) : groups.length === 0 ? (
                <li>
                    <Empty className="py-4 text-xs">
                        <EmptyHeader>
                            <EmptyDescription>Loading projects…</EmptyDescription>
                        </EmptyHeader>
                    </Empty>
                </li>
            ) : groups.map(({ project, chats }, index) => {
                const projectPath = project.directoryPath
                const label = projectLabel(projectRegistry, projectPath)
                const missing = isFolderMissing(project)
                const expanded = expandedByPath[projectPath] ?? Boolean(project.isDefault || projectPath === activeProjectPath)
                const status = conversationSummariesStatusByProjectPath[projectPath] ?? 'idle'
                const more = moreByPath[projectPath]
                const setMore = (next?: ChatListExpansion) => setMoreByPath(current => ({ ...current, [projectPath]: next }))
                const search = (query: string) => setMore({ limit: FIRST_PAGE, query })
                const query = more?.query.trim().toLowerCase()
                const { roots, agents } = groupAgents(chats)
                const childrenOf = (chat: ProjectConversationSummary) => query ? [] : agents.get(chat.conversation_id) ?? []
                const selected = (chat: ProjectConversationSummary) => projectPath === activeProjectPath && chat.conversation_id === activeConversationId
                const matches = query ? chats.filter(chat =>
                    chat.title.toLowerCase().includes(query)
                    || chat.conversation_handle?.toLowerCase().includes(query)
                    || plainPreview(chat.last_message_preview ?? '', chat.last_message_role).toLowerCase().includes(query)
                ) : roots
                const limit = more?.limit ?? RECENT_CHATS_PER_PROJECT
                const activeIndex = matches.findIndex(chat => selected(chat) || childrenOf(chat).some(selected))
                const visibleChats = matches.slice(0, limit)
                if (activeIndex >= limit) visibleChats.push(matches[activeIndex])
                const remaining = matches.length - visibleChats.length
                const hiddenAttention = matches.some((chat, i) => i >= limit && i !== activeIndex
                    && (needsAttention(chat) || childrenOf(chat).some(needsAttention)))
                const searchable = chats.length > FIRST_PAGE || agents.size > 0
                const showSearch = more && (searchable || more.query)
                const canExpand = remaining > 0 || (!more && searchable)
                // Follow the newly revealed rows instead of the button moving past them.
                const showMore = (button: HTMLButtonElement, keyboard: boolean) => {
                    const list = button.closest('ul')
                    flushSync(() => setMore({ limit: limit + MORE_CHATS, query: more?.query ?? '' }))
                    const input = keyboard && !more ? list?.querySelector('input') : null
                    const firstNew = activeIndex === limit ? limit + 1 : limit
                    const target = input ?? list?.querySelectorAll<HTMLButtonElement>('[data-conversation-id]:not([data-agent])')[firstNew]
                    target?.focus()
                }
                const collapse = (control: HTMLElement) => {
                    const list = control.closest('ul')
                    flushSync(() => setMore())
                    list?.querySelector<HTMLButtonElement>('[data-testid="chats-project-more"]')?.focus()
                }
                const showLess = (
                    <Button type="button" variant="ghost" size="xs" onClick={event => collapse(event.currentTarget)} className="text-muted-foreground">
                        Show less
                    </Button>
                )
                const renderChat = (conversation: ProjectConversationSummary, agent: boolean, disclosure?: ReactNode) => {
                    const isActiveConversation = !projectPagePath && selected(conversation)
                    const isDeletingConversation = pendingDeleteConversationId === conversation.conversation_id
                    const chatState = requests.has(conversation.conversation_id) ? 'needs-you' : chatStatus(conversation, readState)
                    const busy = chatState === "working" || chatState === "needs-you"
                    return (
                        <li key={conversation.conversation_id} className={cn("group/thread relative", agent && "ml-5 border-l border-border")} title={conversation.title}>
                            {STATUS_DOT[chatState] ? (
                                <span aria-hidden="true" className={cn("pointer-events-none absolute left-3 top-[13px] size-[7px] rounded-full", STATUS_DOT[chatState])} />
                            ) : null}
                            <SidePanelRow
                                data-testid="chats-chat-row"
                                data-conversation-id={conversation.conversation_id}
                                data-agent={agent || undefined}
                                data-chat-status={chatState}
                                onClick={() => onSelectConversationThread(projectPath, conversation.conversation_id)}
                                selected={isActiveConversation}
                                // The row's name is its visible title; the ID and age are read as its description.
                                aria-describedby={`chat-row-meta-${conversation.conversation_id}`}
                                title={chatState === "unread" ? <span className="font-semibold">{conversation.title}</span> : conversation.title}
                                meta={(
                                    <span id={`chat-row-meta-${conversation.conversation_id}`} aria-hidden data-testid="chats-chat-row-meta" className={disclosure ? "block truncate pr-[5.25rem]" : undefined}>
                                        {chatState === "unread" ? <span className="sr-only">Unread · </span> : null}
                                        {conversation.conversation_handle && <>
                                            <span className={disclosure && busy ? "sr-only" : "font-mono"}>{conversation.conversation_handle}</span>
                                            {disclosure ? <span className="sr-only"> · </span> : ' · '}
                                        </>}
                                        {chatState === "needs-you" ? <span className="text-warning">Needs you</span>
                                            : chatState === "working" ? <span className="text-info">Working…</span>
                                            : <span className={disclosure && conversation.conversation_handle ? "sr-only" : undefined}>{formatConversationAgeShort(conversation.updated_at)}</span>}
                                    </span>
                                )}
                                className="py-1.5 pl-7 pr-8"
                            />
                            {disclosure}
                            <button
                                type="button"
                                aria-label={`Delete thread ${conversation.title}`}
                                data-testid={`project-thread-delete-${conversation.conversation_id}`}
                                onClick={() => {
                                    void onDeleteConversationThread(projectPath, conversation.conversation_id, conversation.title)
                                }}
                                disabled={isDeletingConversation}
                                className="absolute right-2 top-1/2 -translate-y-1/2 rounded-sm p-0.5 text-muted-foreground opacity-0 transition-opacity hover:text-destructive focus-visible:opacity-100 group-hover/thread:opacity-100 group-focus-within/thread:opacity-100"
                            >
                                <Trash2 className="size-3.5" />
                            </button>
                        </li>
                    )
                }
                return (
                    <li
                        key={projectPath}
                        data-testid="chats-project-group"
                        data-project-path={projectPath}
                        data-folder-missing={missing ? 'true' : undefined}
                    >
                        <div onDragOver={(event) => {
                            if (dragging && dragging !== projectPath && !project.isDefault && projectRegistry[dragging]?.isFavorite === project.isFavorite) {
                                event.preventDefault()
                                setDropTarget(projectPath)
                            }
                        }} onDragLeave={(event) => {
                            // Moving onto the row's own buttons fires dragleave; only clear when the pointer leaves the row.
                            if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropTarget(null)
                        }} onDrop={(event) => {
                            if (!dragging) return
                            event.preventDefault()
                            moveProject(dragging, index)
                            setDragging(null)
                            setDropTarget(null)
                        }} className={cn(
                            "group/project relative flex h-8 items-center gap-1 rounded-lg border pl-1 pr-1.5",
                            projectPagePath === projectPath ? "border-border bg-background" : "border-transparent",
                            dragging === projectPath && "opacity-50",
                        )}>
                            {/* The dragged project takes this row's place: it lands below the row when moving down, above when moving up. */}
                            {dragging && dropTarget === projectPath && (
                                <span aria-hidden data-testid="chats-project-drop-indicator" className={cn(
                                    "pointer-events-none absolute inset-x-1 h-0.5 rounded-full bg-primary",
                                    groups.findIndex(({ project }) => project.directoryPath === dragging) < index ? "-bottom-1" : "-top-1",
                                )} />
                            )}
                            {/* The project's name shows or hides its chats; its settings are behind the gear. */}
                            <button
                                type="button"
                                data-testid="chats-project-toggle"
                                draggable={!project.isDefault}
                                title={project.isDefault ? undefined : "Drag to reorder, or use Alt + Up or Down"}
                                aria-keyshortcuts={project.isDefault ? undefined : "Alt+ArrowUp Alt+ArrowDown"}
                                onDragStart={(event) => {
                                    event.dataTransfer.effectAllowed = "move"
                                    event.dataTransfer.setData("text/plain", label)
                                    setDragging(projectPath)
                                }}
                                onDragEnd={() => { setDragging(null); setDropTarget(null) }}
                                onKeyDown={(event) => {
                                    if (!project.isDefault && event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
                                        event.preventDefault()
                                        moveProject(projectPath, index + (event.key === "ArrowUp" ? -1 : 1))
                                    }
                                }}
                                aria-expanded={expanded}
                                aria-label={`${expanded ? 'Collapse' : 'Expand'} ${label}`}
                                onClick={() => {
                                    if (more) setMore()
                                    setExpandedByPath((current) => ({ ...current, [projectPath]: !expanded }))
                                }}
                                className="flex h-full min-w-0 flex-1 items-center gap-1 rounded-md text-left outline-none focus-visible:ring-2 focus-visible:ring-ring"
                            >
                                <span className="flex size-6 shrink-0 items-center justify-center text-muted-foreground">
                                    {expanded ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                                </span>
                                <span
                                    data-testid="chats-project-name"
                                    title={missing ? `${projectPath} (folder missing)` : projectPath}
                                    className={cn("min-w-0 truncate text-sm font-semibold", missing ? "text-muted-foreground" : "text-foreground")}
                                >
                                    {label}
                                </span>
                            </button>
                            {!expanded && chats.some(needsAttention) && (
                                <span className="shrink-0 text-xs text-warning">Needs you</span>
                            )}
                            {!project.isDefault && (
                                <button type="button" aria-label={`${project.isFavorite ? "Unpin" : "Pin"} ${label}`}
                                    title={project.isFavorite ? "Unpin project" : "Pin project"}
                                    className={project.isFavorite ? iconButtonClassName : rowActionClassName}
                                    onClick={() => void togglePin(projectPath)}>
                                    <Pin className={cn("size-3.5", project.isFavorite && "fill-current")} />
                                </button>
                            )}
                            {missing ? (
                                <span data-testid="chats-project-missing" className="shrink-0 rounded-full bg-warning/10 px-1.5 py-px text-xs font-medium text-warning">folder missing</span>
                            ) : project.isDefault ? (
                                <span className="shrink-0 text-xs text-muted-foreground">default</span>
                            ) : chats.length > 0 ? (
                                <span className="shrink-0 text-xs text-muted-foreground">{chats.length}</span>
                            ) : null}
                            <button
                                type="button"
                                data-testid="chats-project-settings"
                                aria-label={`Project settings for ${label}`}
                                title="Project settings"
                                onClick={() => openProjectPage(projectPath, 'settings')}
                                className={rowActionClassName}
                            >
                                <Settings className="size-3.5" />
                            </button>
                            {!missing ? (
                                <button
                                    type="button"
                                    data-testid="chats-project-new-chat"
                                    aria-label={`New chat in ${label}`}
                                    title={`New chat in ${label}`}
                                    onClick={() => { void onCreateConversationThread(projectPath) }}
                                    className={rowActionClassName}
                                >
                                    <Plus className="size-3.5" />
                                </button>
                            ) : null}
                        </div>
                        {expanded ? (
                            <ul className="flex flex-col gap-px pb-1 pt-0.5">
                                {showSearch ? (
                                    <li className="flex items-center gap-1 py-1 pl-7 pr-1">
                                        <input
                                            type="search"
                                            aria-label={`Search chats in ${label}`}
                                            placeholder="Search chats"
                                            className="h-7 min-w-0 flex-1 rounded-md border border-border bg-background px-2 text-sm outline-none focus:ring-2 focus:ring-ring"
                                            value={more.query}
                                            onChange={event => search(event.target.value)}
                                            onKeyDown={event => {
                                                if (event.key !== 'Escape') return
                                                event.preventDefault()
                                                if (more.query) search('')
                                                else collapse(event.currentTarget)
                                            }}
                                        />
                                        {showLess}
                                    </li>
                                ) : null}
                                {status === 'error' && chats.length === 0 ? (
                                    <li className="py-1 pl-7 pr-2"><InlineError dense>Unable to restore the thread list.</InlineError></li>
                                ) : chats.length === 0 ? (
                                    <li className="py-1 pl-7 pr-2 text-xs text-muted-foreground" {...(status === 'ready' ? {} : { 'data-testid': 'project-thread-list-loading', 'aria-live': 'polite' as const })}>
                                        {status !== 'ready' ? 'Restoring chats…' : project.isDefault ? 'Chats outside a repository land here.' : 'No chats yet.'}
                                    </li>
                                ) : !matches.length ? (
                                    <li role="status" className="py-1 pl-7 text-xs text-muted-foreground">No matching chats</li>
                                ) : visibleChats.map(root => (
                                    <ChatRows key={root.conversation_id} root={root} agents={childrenOf(root)}
                                        selected={selected} needsAttention={needsAttention} renderChat={renderChat} />
                                ))}
                                {canExpand || (more && !showSearch) ? (
                                    <li className="ml-7 flex gap-1">
                                        {canExpand && (
                                            <Button
                                                type="button"
                                                variant="ghost"
                                                size="xs"
                                                data-testid="chats-project-more"
                                                onClick={event => showMore(event.currentTarget, !remaining || event.detail === 0)}
                                                className="text-muted-foreground"
                                            >
                                                {!remaining ? 'Search chats' : remaining > MORE_CHATS ? `Show ${MORE_CHATS} more` : `${remaining} more`}
                                                {hiddenAttention && <span className="text-warning">· Needs you</span>}
                                            </Button>
                                        )}
                                        {more && !showSearch && showLess}
                                    </li>
                                ) : null}
                            </ul>
                        ) : null}
                    </li>
                )
            })}
        </ul>
    )
}

/** Keep the selected agent in view even when the others are folded away. */
function ChatRows({ root, agents, selected, needsAttention, renderChat }: {
    root: ProjectConversationSummary
    agents: ProjectConversationSummary[]
    selected: (chat: ProjectConversationSummary) => boolean
    needsAttention: (chat: ProjectConversationSummary) => boolean
    renderChat: (chat: ProjectConversationSummary, agent: boolean, disclosure?: ReactNode) => ReactNode
}) {
    // Remember which older agents were hidden when opened. New arrivals and
    // completions must not displace a row the user is reading.
    const [hidden, setHidden] = useState<Set<string> | null>(null)
    if (!agents.length) return renderChat(root, false)

    const waiting = agents.filter(needsAttention).length
    const working = agents.filter(agent => agent.running).length
    const summary = waiting ? `${waiting} need${waiting === 1 ? 's' : ''} you`
        : working ? `${working} working`
        : `${agents.length} agent${agents.length === 1 ? '' : 's'}`
    const visible = agents.filter(agent => selected(agent) || (hidden && (!hidden.has(agent.conversation_id) || needsAttention(agent))))
    const earlier = agents.length - visible.length
    const toggle = () => {
        const older = agents.slice(0, -RECENT_AGENTS).filter(agent => !agent.running && !needsAttention(agent) && !selected(agent))
        setHidden(hidden ? null : new Set(older.map(agent => agent.conversation_id)))
    }
    const disclosure = (
        <button
            type="button"
            aria-expanded={hidden !== null}
            aria-label={`${hidden ? 'Hide' : 'Show'} agents for ${root.title}, ${summary}`}
            className={cn("absolute bottom-1 right-7 flex items-center rounded px-1 text-xs leading-5 hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring",
                waiting ? "text-warning" : working ? "text-info" : "text-muted-foreground")}
            onClick={toggle}
        >
            {hidden ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
            {summary}
        </button>
    )
    return <>
        {renderChat(root, false, disclosure)}
        {visible.map(agent => renderChat(agent, true))}
        {hidden && earlier > 0 && (
            <li className="ml-10">
                <Button variant="ghost" size="xs" className="text-muted-foreground"
                    onClick={event => {
                        const list = event.currentTarget.closest('ul')
                        const first = agents.find(agent => !visible.includes(agent))
                        flushSync(() => setHidden(new Set()))
                        Array.from(list?.querySelectorAll<HTMLButtonElement>('[data-agent]') ?? [])
                            .find(row => row.dataset.conversationId === first?.conversation_id)?.focus()
                    }}>
                    {earlier} earlier agent{earlier === 1 ? '' : 's'}
                </Button>
            </li>
        )}
    </>
}
