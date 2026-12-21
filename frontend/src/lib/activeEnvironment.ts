import { useSyncExternalStore } from 'react'
import {
    ApiHttpError,
    ApiSchemaError,
    asOptionalNullableString,
    asOptionalString,
    asOptionalStringArray,
    expectObjectRecord,
    expectString,
    fetchJsonWithValidation,
} from './api/shared'

/** The versions this browser bundle speaks: `PROTOCOL_VERSION` and `UI_API_VERSION` in crates/spark-storage/src/environment.rs. */
export const EXPECTED_PROTOCOL_VERSION = 3
export const EXPECTED_UI_API_VERSION = 5

export type EnvironmentDescriptor = {
    environment_id: string
    display_name: string
    protocol_version: number
    ui_api_version: number
    spark_version: string
    /** Only the authenticated descriptor, `GET /workspace/api/environment`, carries it. */
    build_id?: string
    desktop_updates?: true
}

export type EnvironmentLink = {
    environment_id: string
    origin: string
    label: string
    cert_sha256?: string
    created_at: string
}

export type LanSharingStatus = {
    enabled: boolean
    active: boolean
    port: number | null
    display_name: string
    cert_sha256: string | null
    origins: string[]
    error: string | null
}

export type PeerToken = {
    token_id: string
    label: string
    created_at: string
    revoked_at: string | null
    /** The token authenticating the request that listed it. */
    is_current: boolean
}

/** `revoked` marks a revoke the server confirmed before a listing supplied its time. */
export type PeerTokenRow = PeerToken & { revoked?: boolean }

export type ResourceStatus = 'idle' | 'loading' | 'ready' | 'failed'

export type ActiveMachineName = {
    /** Display name used consistently across the switcher and Machines settings. */
    name: string
    isRemote: boolean
    /** Remote's self-reported display_name only when a saved link nickname differs. */
    reportedName: string | null
}

// `refused`: the link no longer reaches the Spark it paired with, which revoked this Spark's credential or was replaced
// by another environment, or this Spark no longer links it, until it is paired again; or, linked anew since a check
// failed, until Retry checks the new link.
type RemoteEnvironmentStatus = 'ready' | 'checking' | 'incompatible' | 'unreachable' | 'refused'

type ActiveEnvironmentState = {
    /** Environment currently mounted in the workspace (`null` = this local machine). */
    activeEnvironmentId: string | null
    /** Tab currently selected by the user; differs from activeEnvironmentId while checking or blocked. */
    selectedEnvironmentId: string | null
    status: RemoteEnvironmentStatus
    /** What the mounted environment's own last check found: while it failed, its workspace stays hidden, whatever else is checked. */
    activeCheck: Check
    localDescriptor: EnvironmentDescriptor | null
    localDescriptorStatus: ResourceStatus
    remoteDescriptor: EnvironmentDescriptor | null
    error: string | null
    links: EnvironmentLink[]
    linksLoaded: boolean
    linksError: string | null
    localSharing: LanSharingStatus | null
    localSharingStatus: ResourceStatus
    localTokens: PeerTokenRow[]
    localTokensStatus: ResourceStatus
    localMachinesLoading: boolean
}

export const ENVIRONMENT_LINKS_CHANGED_EVENT = 'spark:environment-links-changed'

export function environmentProxyPrefix(environmentId: string | null | undefined): string {
    return environmentId ? `/workspace/api/environments/links/${encodeURIComponent(environmentId)}/proxy` : ''
}

function parseEnvironmentDescriptor(payload: unknown, endpoint: string): EnvironmentDescriptor {
    const record = expectObjectRecord(payload, endpoint)
    return {
        environment_id: expectString(record.environment_id, endpoint, 'environment_id'),
        display_name: expectString(record.display_name, endpoint, 'display_name'),
        protocol_version: typeof record.protocol_version === 'number' ? record.protocol_version : 0,
        // Missing ui_api_version means an older Spark build that predates the lockstep check.
        ui_api_version: typeof record.ui_api_version === 'number' ? record.ui_api_version : 0,
        spark_version: asOptionalString(record.spark_version) ?? '',
        build_id: asOptionalString(record.build_id),
        ...(record.desktop_updates === true ? { desktop_updates: true } : {}),
    }
}

export function parseEnvironmentLink(payload: unknown, endpoint: string): EnvironmentLink {
    const row = expectObjectRecord(payload, endpoint)
    const cert_sha256 = asOptionalString(row.cert_sha256)
    return {
        environment_id: expectString(row.environment_id, endpoint, 'environment_id'),
        origin: expectString(row.origin, endpoint, 'origin'),
        label: asOptionalString(row.label) ?? '',
        ...(cert_sha256 ? { cert_sha256 } : {}),
        created_at: asOptionalString(row.created_at) ?? '',
    }
}

export function parseEnvironmentLinks(payload: unknown, endpoint: string): EnvironmentLink[] {
    const record = expectObjectRecord(payload, endpoint)
    const items = Array.isArray(record.links) ? record.links : []
    return items.map((item) => parseEnvironmentLink(item, endpoint))
}

export function parseLanSharingStatus(payload: unknown, endpoint: string): LanSharingStatus {
    const record = expectObjectRecord(payload, endpoint)
    if (typeof record.enabled !== 'boolean') {
        throw new ApiSchemaError(endpoint, 'Expected "enabled" to be a boolean.')
    }
    if (typeof record.active !== 'boolean') {
        throw new ApiSchemaError(endpoint, 'Expected "active" to be a boolean.')
    }
    if (record.port !== null && record.port !== undefined && typeof record.port !== 'number') {
        throw new ApiSchemaError(endpoint, 'Expected "port" to be a number or null.')
    }
    const origins = record.origins === undefined ? [] : asOptionalStringArray(record.origins)
    if (!origins) {
        throw new ApiSchemaError(endpoint, 'Expected "origins" to be an array of strings.')
    }
    return {
        enabled: record.enabled,
        active: record.active,
        port: record.port ?? null,
        display_name: asOptionalString(record.display_name) ?? '',
        cert_sha256: asOptionalNullableString(record.cert_sha256) ?? null,
        origins,
        error: asOptionalNullableString(record.error) ?? null,
    }
}

export function parsePeerTokens(payload: unknown, endpoint: string): PeerToken[] {
    const record = expectObjectRecord(payload, endpoint)
    const items = Array.isArray(record.tokens) ? record.tokens : []
    return items.map((item) => {
        const row = expectObjectRecord(item, endpoint)
        return {
            token_id: expectString(row.token_id, endpoint, 'token_id'),
            label: asOptionalString(row.label) ?? '',
            created_at: asOptionalString(row.created_at) ?? '',
            revoked_at: asOptionalNullableString(row.revoked_at) ?? null,
            is_current: row.is_current === true,
        }
    })
}

/**
 * An environment's descriptor (`environmentId` `null`: this machine), by default the active one's: the public
 * `/environment`, or the authenticated `/workspace/api/environment`, which also checks the link's credential. This
 * machine's public one is its report of the versions it runs, whoever asks, such as Settings: it is recorded.
 */
export function fetchEnvironmentDescriptor(
    environmentId: string | null = state.activeEnvironmentId,
    path: '/environment' | '/workspace/api/environment' = '/environment',
): Promise<EnvironmentDescriptor> {
    const url = `${environmentProxyPrefix(environmentId)}${path}`
    const request = fetchJsonWithValidation(url, undefined, `GET ${url}`, parseEnvironmentDescriptor)
    if (url === '/environment') recordLocalDescriptor(request)
    return request
}

export function fetchLocalEnvironmentLinks(): Promise<EnvironmentLink[]> {
    return fetchJsonWithValidation(
        '/workspace/api/environments/links',
        undefined,
        'GET /workspace/api/environments/links',
        parseEnvironmentLinks,
    )
}

function fetchLocalLanSharing(): Promise<LanSharingStatus> {
    return fetchJsonWithValidation(
        '/environment/sharing',
        undefined,
        'GET /environment/sharing',
        parseLanSharingStatus,
    )
}

function fetchLocalPeerTokens(): Promise<PeerToken[]> {
    return fetchJsonWithValidation(
        '/workspace/api/environment/tokens',
        undefined,
        'GET /workspace/api/environment/tokens',
        parsePeerTokens,
    )
}

type Check = Pick<ActiveEnvironmentState, 'status' | 'error' | 'remoteDescriptor'>
const READY_LOCAL: Check = { status: 'ready', error: null, remoteDescriptor: null }

const INITIAL_STATE: ActiveEnvironmentState = {
    activeEnvironmentId: null,
    selectedEnvironmentId: null,
    status: 'ready',
    activeCheck: READY_LOCAL,
    localDescriptor: null,
    localDescriptorStatus: 'idle',
    remoteDescriptor: null,
    error: null,
    links: [],
    linksLoaded: false,
    linksError: null,
    localSharing: null,
    localSharingStatus: 'idle',
    localTokens: [],
    localTokensStatus: 'idle',
    localMachinesLoading: false,
}

let state: ActiveEnvironmentState = { ...INITIAL_STATE }
const listeners = new Set<() => void>()
let switchSequence = 0
let refreshSequence = 0
let localDescriptorSeq = 0
let localSharingSeq = 0
let localTokensSeq = 0
let localMachinesSeq = 0
let localLinksErrorTicket = 0
let linkTicketSeq = 0
let bootstrapListeners = 0
let localMachinesListeners = 0
let focusListening = false
let linksChangedListening = false
let suppressBootstrapLinksRefresh = false
let resetHandler: ((targetEnvironmentId: string | null) => void) | null = null
// The link the latest switch chose, as it was then: one linked anew in its place is another destination. Whether it is
// still current is `unconfirmed` while a change made in Settings leaves that unknown, until a listing tells.
let destination: EnvironmentLink | undefined
let unconfirmed = false
// The latest re-check of the mounted environment, and whether one is running. Those numbered up to `outdated` find
// nothing for it: a newer conclusive answer, a passing Retry or a switch came first.
let reverifySequence = 0
let outdated = 0
let reverifying = false
// Link removals the server confirmed, with the environment they were made on and the last ticket taken then.
// ponytail: grows by one per confirmed removal while the page is open.
const confirmedRemovals: { environmentId: string | null; link: EnvironmentLink; at: number }[] = []

export const takeLinkTicket = () => ++linkTicketSeq

export function recordConfirmedLinkRemoval(environmentId: string | null, link: EnvironmentLink) {
    confirmedRemovals.push({ environmentId, link, at: linkTicketSeq })
}

/**
 * Tracks link listing/mutation ordering for one environment so stale listings never resurrect
 * removed links or overwrite newer saves. Used for local links here and for remote links in Settings.
 */
export class LinkListTracker {
    shownTicket = 0
    listed: { link: EnvironmentLink; first: number }[] = []
    superseded: { link: EnvironmentLink; until: number }[] = []
    readonly environmentId: string | null

    constructor(environmentId: string | null) {
        this.environmentId = environmentId
    }

    reset() {
        this.shownTicket = 0
        this.listed = []
        this.superseded = []
    }

    acceptListing(ticket: number, rows: EnvironmentLink[]): boolean {
        if (ticket <= this.shownTicket) return false
        if (this.superseded.some((old) => ticket <= old.until && rows.some((row) => sameLink(row, old.link)))) {
            return false
        }
        this.shownTicket = ticket
        for (const row of rows) {
            if (!this.listed.some((seen) => sameLink(seen.link, row))) {
                this.listed.push({ link: row, first: linkTicketSeq })
            }
        }
        return true
    }

    seenBefore(sent: number): EnvironmentLink[] {
        return this.listed.filter((seen) => seen.first < sent).map((seen) => seen.link)
    }

    applyAdded(current: EnvironmentLink[], created: EnvironmentLink, sent: number, before: EnvironmentLink[]): EnvironmentLink[] | null {
        const older = (row: EnvironmentLink) =>
            before.some((seen) => sameLink(seen, row))
            || this.listed.some((seen) => seen.first < sent && sameLink(seen.link, row))
        const since = this.listed.some((seen) => seen.first >= sent && sameLink(seen.link, created))
            || confirmedRemovals.some(
                (removal) => removal.environmentId === this.environmentId && removal.at >= sent && sameLink(removal.link, created),
            )
        if (since && !older(created)) return null
        const shown = current.find((row) => row.environment_id === created.environment_id)
        if (shown && !older(shown) && shown.created_at > created.created_at) return null
        this.shownTicket = takeLinkTicket()
        return [...current.filter((row) => row.environment_id !== created.environment_id), created]
    }

    applyRemoved(current: EnvironmentLink[], removed: EnvironmentLink): EnvironmentLink[] {
        this.shownTicket = takeLinkTicket()
        return current.filter((row) => !sameLink(row, removed))
    }

    applySuperseded(
        current: EnvironmentLink[],
        ticket: number,
        latest: EnvironmentLink[],
        oldLink: EnvironmentLink,
        replacement?: EnvironmentLink,
    ): { links: EnvironmentLink[]; acceptedLatest: boolean } {
        this.superseded.push({ link: oldLink, until: linkTicketSeq })
        if (this.acceptListing(ticket, latest)) return { links: latest, acceptedLatest: true }
        if (current.some((row) => sameLink(row, oldLink))) {
            return {
                links: [...current.filter((row) => !sameLink(row, oldLink)), ...(replacement ? [replacement] : [])],
                acceptedLatest: false,
            }
        }
        return { links: current, acceptedLatest: false }
    }
}

const localLinkTracker = new LinkListTracker(null)

function emit() {
    listeners.forEach((listener) => listener())
}

function updateState(patch: Partial<ActiveEnvironmentState>) {
    state = { ...state, ...patch }
    emit()
}

export function registerEnvironmentResetHandler(handler: (targetEnvironmentId: string | null) => void) {
    resetHandler = handler
}

export function getActiveEnvironmentState(): ActiveEnvironmentState {
    return state
}

export function getActiveEnvironmentId(): string | null {
    return state.activeEnvironmentId
}

/** A check that found an environment incompatible, or refusing its link until it is paired again, finds so until a change there. */
export const isFinalCheck = ({ status }: Pick<ActiveEnvironmentState, 'status'>) => status === 'incompatible' || status === 'refused'

/** A failed check, a destination's or the mounted environment's own, hides the workspace behind the error gate. */
export const isWorkspaceBlocked = ({ status, activeCheck }: ActiveEnvironmentState) => (
    (status !== 'ready' && status !== 'checking') || activeCheck.status !== 'ready'
)

/** A leave open editors are asked about: `approved` editors let it pass; once `live` says no, it no longer goes ahead. */
export type NavigationRequest = { proceed: () => void; cancel?: () => void; approved?: object[]; live?: () => boolean }

/**
 * Runs proceed once open editors allow leaving, or cancel when they keep you here; neither runs after a switch to
 * another environment, which the leave would move instead. An editor that holds a leave calls one of them later, or
 * asks again with itself among the `approved` editors, which let it pass, so the others still get their say.
 */
export const requestNavigation = (proceed: () => void, cancel?: () => void, leave: Pick<NavigationRequest, 'approved' | 'live'> = {}) => {
    const environmentId = getActiveEnvironmentId()
    const here = (then?: () => void) => () => { if (getActiveEnvironmentId() === environmentId) then?.() }
    const detail: NavigationRequest = { approved: leave.approved, live: leave.live, proceed: here(proceed), cancel: here(cancel) }
    if (window.dispatchEvent(new CustomEvent('spark:before-navigation', { cancelable: true, detail }))) detail.proceed()
}

export function isRemoteEnvironmentActive(): boolean {
    return state.activeEnvironmentId !== null
}

/** Linking an environment again, even with the same origin and label, makes another row: no field changes in place. */
// ponytail: a listing shows a link's fields, not its credential (spark-storage's EnvironmentLink), so a relink the same
// to the second passes as unchanged; list a credential identity if that matters.
export const sameLink = (a: EnvironmentLink, b: EnvironmentLink) =>
    a.environment_id === b.environment_id && a.origin === b.origin && a.label === b.label && a.cert_sha256 === b.cert_sha256 && a.created_at === b.created_at

/** Resolves a machine's display name for tabs, gates, and fallback labels. */
export function machineLabelFor(
    env: Pick<ActiveEnvironmentState, 'localDescriptor' | 'remoteDescriptor' | 'links'>,
    environmentId: string | null,
    fallback = 'Remote machine',
): string {
    if (environmentId === null) {
        return env.localDescriptor?.display_name || 'This machine'
    }
    const saved = env.links.find((entry) => entry.environment_id === environmentId)?.label?.trim()
    if (saved) return saved
    if (env.remoteDescriptor?.environment_id === environmentId && env.remoteDescriptor.display_name.trim()) {
        return env.remoteDescriptor.display_name.trim()
    }
    return fallback
}

/**
 * Single source of truth for the active machine's display name across EnvironmentSwitcher and
 * EnvironmentLinksCard. For remote machines, prefers the saved link nickname so both views agree,
 * and exposes the remote's self-reported display_name as secondary context only when it differs.
 */
export function selectActiveMachineName(
    env: Pick<ActiveEnvironmentState, 'activeEnvironmentId' | 'localDescriptor' | 'remoteDescriptor' | 'links'>,
    fetchedDescriptor?: EnvironmentDescriptor | null,
): ActiveMachineName {
    const effective = fetchedDescriptor
        ? env.activeEnvironmentId === null
            ? { ...env, localDescriptor: env.localDescriptor?.display_name ? env.localDescriptor : fetchedDescriptor }
            : { ...env, remoteDescriptor: fetchedDescriptor }
        : env
    const name = machineLabelFor(effective, env.activeEnvironmentId)
    if (env.activeEnvironmentId === null) {
        return { name, isRemote: false, reportedName: null }
    }
    const saved = env.links.find((entry) => entry.environment_id === env.activeEnvironmentId)?.label?.trim() || ''
    const selfReported = fetchedDescriptor?.display_name?.trim()
        || (env.remoteDescriptor?.environment_id === env.activeEnvironmentId ? env.remoteDescriptor.display_name.trim() : '')
        || ''
    return {
        name,
        isRemote: true,
        reportedName: saved && selfReported && saved !== selfReported ? selfReported : null,
    }
}

/** Tells the switcher this machine's links changed; `update` shows the change in its tabs at once, before they reload. */
export function notifyEnvironmentLinksChanged(
    update?: (links: EnvironmentLink[]) => EnvironmentLink[],
    skipBootstrapRefresh = false,
) {
    if (update) {
        // A listing already in flight may predate the change; the reload this event starts replaces it.
        refreshSequence += 1
        const previous = state.links
        let links = update(previous)
        // A change Settings confirmed may be older than the row a switch awaits, as an answer that arrives late is: that
        // row stays until the reload shows which is current, unless the change removed that very row.
        const pending = state.selectedEnvironmentId
        if (pending !== null && pending !== state.activeEnvironmentId && destination) {
            const before = previous.find((row) => row.environment_id === pending)
            const after = links.find((row) => row.environment_id === pending)
            const unchanged = before && after ? sameLink(before, after) : before === after
            if (!unchanged && !(before && !after && sameLink(before, destination))) {
                unconfirmed = true
                links = [...links.filter((row) => row.environment_id !== pending), ...(before ? [before] : [])]
            }
        }
        updateState({ links })
        dropRemovedDestination(previous, false)
    }
    suppressBootstrapLinksRefresh = skipBootstrapRefresh
    try {
        window.dispatchEvent(new Event(ENVIRONMENT_LINKS_CHANGED_EVENT))
    } finally {
        suppressBootstrapLinksRefresh = false
    }
}

/**
 * A destination removed or linked anew, here or in another tab, while it is checked or its switch awaits approval is no
 * longer one to switch to, whatever its check or the open editors answer: the workspace mounted stays, with its edits.
 * A mounted environment no longer linked fails for good, its live connection closed, until Retry passes or you leave it;
 * one linked anew since a check failed, until Retry checks the new link. This Spark's own mismatch wins over both.
 */
function dropRemovedDestination(previous: EnvironmentLink[], listed = true) {
    const linked = (environmentId: string, links = state.links) => links.find((link) => link.environment_id === environmentId)
    const active = state.activeEnvironmentId
    const now = active === null ? undefined : linked(active)
    const before = active === null ? undefined : linked(active, previous)
    const gone = active !== null && state.linksLoaded && !now
    const replaced = now && before && !sameLink(now, before)
    if (gone || replaced) {
        // Checks still running, sent for the link as it was, find nothing for it: automatic ones, and a Retry's, which
        // runs only while it is the one chosen. A switch elsewhere awaiting approval carries on.
        outdated = reverifySequence
        if (state.selectedEnvironmentId === active) switchSequence += 1
        // Failures they found for the old link no longer apply; this Spark's own mismatch still wins.
        if (gone) applyActiveCheck(unlinked())
        else if (now && state.activeCheck.status !== 'ready') applyActiveCheck(relinked(now.label || now.environment_id))
    }
    const pending = state.selectedEnvironmentId
    if (pending === null || pending === active) return
    const current = linked(pending)
    // Short of a listing, only a change that removed the row a switch awaits drops it.
    if (!current || (listed && destination && !sameLink(current, destination))) {
        switchSequence += 1
        showActiveEnvironment()
    }
}

function linkLabelFor(environmentId: string): string {
    const link = state.links.find((entry) => entry.environment_id === environmentId)
    return link?.label || environmentId
}

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error))

const speaksThisBundle = (descriptor: EnvironmentDescriptor) =>
    descriptor.ui_api_version === EXPECTED_UI_API_VERSION && descriptor.protocol_version === EXPECTED_PROTOCOL_VERSION

export function describeEnvironmentVersion(descriptor: EnvironmentDescriptor): string {
    return [
        descriptor.ui_api_version > 0 ? `UI API v${descriptor.ui_api_version}` : 'unversioned UI API',
        descriptor.protocol_version > 0 ? `protocol v${descriptor.protocol_version}` : 'unversioned protocol',
        descriptor.spark_version ? `Spark ${descriptor.spark_version}` : '',
        descriptor.build_id ? `build ${descriptor.build_id}` : '',
    ].filter(Boolean).join(' · ')
}

const BUNDLE_VERSIONS = `UI API v${EXPECTED_UI_API_VERSION} · protocol v${EXPECTED_PROTOCOL_VERSION}`

/** This Spark, upgraded under the page, no longer speaks its bundle's versions: only a reload helps, whatever a peer answers. */
const describeStalePage = (local: EnvironmentDescriptor) =>
    `This page was loaded for ${BUNDLE_VERSIONS}, but this Spark now runs ${describeEnvironmentVersion(local)}. Reload the page to load its current UI.`

function describeCompatibilityMismatch(name: string, local: EnvironmentDescriptor | null, remote: EnvironmentDescriptor): string {
    if (local && !speaksThisBundle(local)) return describeStalePage(local)
    const here = local ? `this Spark runs ${describeEnvironmentVersion(local)}` : `this page was loaded for ${BUNDLE_VERSIONS}`
    return `${name} runs ${describeEnvironmentVersion(remote)}, while ${here}. Update Spark so both environments match.`
}

const unreachable = (error: string): Check => ({ status: 'unreachable', error, remoteDescriptor: null })
const stalePage = (local: EnvironmentDescriptor, remote: EnvironmentDescriptor | null = null): Check =>
    ({ status: 'incompatible', error: describeStalePage(local), remoteDescriptor: remote })
const unlinked = (): Check => ({ status: 'refused', remoteDescriptor: null, error: 'This connection was removed. Return to this machine and reconnect in Settings with a new invite.' })
const relinked = (name: string): Check => ({ status: 'refused', remoteDescriptor: null, error: `${name} has a new connection. Retry to check it.` })
/** This Spark's own mismatch, once it reports one, wins over whatever a check of a linked environment found. */
const overStalePage = (check: Check): Check => {
    const local = state.localDescriptor
    return local && !speaksThisBundle(local) ? stalePage(local, check.remoteDescriptor) : check
}

// This Spark's descriptor requests, numbered as sent, and how many were sent when it last reported a mismatch.
let localRequests = 0
let mismatchSeenAt = 0

/**
 * Records this Spark's answer to a request for its descriptor. A mismatch always counts, whatever answered before it; a
 * compatible answer only to a request sent since the last mismatch was seen, as one sent before an upgrade can arrive
 * after it. A mismatch fails at once the linked environment mounted, its live connection closed, and shows on the one
 * chosen, whatever their checks still running find: a switch to another linked environment awaiting approval goes no
 * further, one back to this machine stays for open editors to answer, and a check of the one chosen still running,
 * though shown failed, only fills in its versions.
 */
function recordLocalDescriptor(request: Promise<EnvironmentDescriptor>) {
    const sent = ++localRequests
    request.then((local) => {
        const compatible = speaksThisBundle(local)
        if (compatible && sent <= mismatchSeenAt) return
        updateState({ localDescriptor: local })
        if (compatible) return
        mismatchSeenAt = localRequests
        const { activeEnvironmentId: active, selectedEnvironmentId: selected } = state
        if (active !== null) applyActiveCheck(stalePage(local, state.activeCheck.remoteDescriptor))
        if (selected !== active) {
            if (selected !== null && state.status === 'ready') switchSequence += 1
            updateState(stalePage(local, state.remoteDescriptor))
        }
    }, () => {})
}

// The environment that answered a descriptor request: the one its descriptor names, or the other one the proxy refused
// with a 502 naming it in `answered_as`. None answered one the proxy refused naming none, such as a gateway's.
const answeredAs = (result: PromiseSettledResult<EnvironmentDescriptor>): string | undefined => result.status === 'fulfilled'
    ? result.value.environment_id
    : result.reason instanceof ApiHttpError && result.reason.status === 502
        ? asOptionalString((result.reason.payload as { answered_as?: unknown } | null)?.answered_as)
        : undefined

/**
 * Checks a linked environment before its workspace shows: its authenticated descriptor must name it, and it and this
 * machine, as each runs now, must both speak this bundle's versions. A public descriptor, an older peer's or one a
 * gateway's answer leaves to tell, only explains a mismatch or another identity. It throws when this machine or the
 * link's proxy gives no answer, such as while the peer restarts.
 */
async function checkRemoteEnvironment(environmentId: string): Promise<Check> {
    const name = linkLabelFor(environmentId)
    // This machine's descriptor is asked for alongside. A refused credential, another identity, a link this Spark no
    // longer has or a peer speaking other versions doesn't wait for it, which then explains a mismatch only if already in.
    const localRequest = fetchEnvironmentDescriptor(null)
    let localSoFar = null as EnvironmentDescriptor | null
    localRequest.then((local) => { localSoFar = local }, () => {})
    const localAnswer = Promise.allSettled([localRequest])
    const [authenticated] = await Promise.allSettled([fetchEnvironmentDescriptor(environmentId, '/workspace/api/environment')])
    const error = authenticated.status === 'rejected' ? authenticated.reason : null
    const status = error instanceof ApiHttpError ? error.status : 0
    // A refused credential, another environment answering at the link's origin, or a peer speaking other versions is
    // final whatever this machine answers.
    if (status === 401) {
        return { status: 'refused', remoteDescriptor: null, error: `${name} denied access. Remove the connection in Settings and reconnect with a new invite from ${name}.` }
    }
    // An older peer has no authenticated descriptor (404); an answer naming no environment (502) may be a gateway's while
    // the peer is down. The public descriptor tells which environment, if any, is there.
    const fallback = (status === 404 || status === 502) && answeredAs(authenticated) === undefined
    const [found] = fallback ? await Promise.allSettled([fetchEnvironmentDescriptor(environmentId)]) : [authenticated]
    const other = answeredAs(found)
    if (other !== undefined && other !== environmentId) {
        return { status: 'refused', remoteDescriptor: null, error: `A different machine answered instead of ${name}. Check the machine, then remove the connection in Settings and reconnect with a new invite.` }
    }
    // This Spark's proxy answers both with a 404 once it no longer links the environment.
    const missing = status === 404 && found.status === 'rejected' && found.reason instanceof ApiHttpError && found.reason.status === 404
    if (missing) return unlinked()
    const remote = found.status === 'fulfilled' ? found.value : null
    const incompatible = (peer: EnvironmentDescriptor, local: EnvironmentDescriptor | null): Check =>
        ({ status: 'incompatible', error: describeCompatibilityMismatch(name, local, peer), remoteDescriptor: peer })
    if (remote && !speaksThisBundle(remote)) return incompatible(remote, localSoFar)
    const [localResult] = await localAnswer
    const local = localResult.status === 'fulfilled' ? localResult.value : null
    if (local && !speaksThisBundle(local)) return stalePage(local, remote)
    if (localResult.status === 'rejected') {
        throw new Error(`Could not verify this Spark server’s version: ${errorText(localResult.reason)}`)
    }
    if (fallback) return unreachable(errorText(error))
    if (!remote) throw error
    return { status: 'ready', error: null, remoteDescriptor: remote }
}

/** Silently loads this machine's descriptor and linked environments for the top-level switcher, each applied as it answers. */
export async function refreshLocalEnvironments(): Promise<void> {
    await Promise.all([
        fetchEnvironmentDescriptor(null).catch(() => {}),
        refreshLocalLinks().catch(() => {}),
    ])
}

/** Shared local links listing used by both the switcher and Machines settings. */
export async function refreshLocalLinks(options?: { recordError?: boolean }): Promise<EnvironmentLink[]> {
    const seq = ++refreshSequence
    const ticket = takeLinkTicket()
    const links = await fetchLocalEnvironmentLinks().catch((error) => {
        if (seq === refreshSequence && unconfirmed) {
            unconfirmed = false
            switchSequence += 1
            showActiveEnvironment()
        }
        if (options?.recordError && ticket > localLinkTracker.shownTicket) {
            localLinksErrorTicket = ticket
            updateState({
                linksLoaded: false,
                linksError: 'Could not load connected machines. Try refreshing.',
            })
        }
        throw error
    })
    if (seq === refreshSequence) {
        unconfirmed = false
        if (localLinkTracker.acceptListing(ticket, links)) {
            const previous = state.links
            updateState({
                links,
                linksLoaded: true,
                ...(localLinksErrorTicket < ticket ? { linksError: null } : {}),
            })
            dropRemovedDestination(previous)
        }
    }
    return links
}

/** Refreshes local peer tokens (machines granted access to this machine) in the shared local store. */
export async function refreshLocalTokens(): Promise<PeerToken[] | null> {
    const seq = ++localTokensSeq
    if (state.localTokensStatus === 'idle') updateState({ localTokensStatus: 'loading' })
    try {
        const rows = await fetchLocalPeerTokens()
        if (seq !== localTokensSeq) return null
        updateState({ localTokens: rows, localTokensStatus: 'ready' })
        return rows
    } catch {
        if (seq !== localTokensSeq) return null
        updateState({ localTokensStatus: 'failed' })
        return null
    }
}

/** Refreshes local LAN sharing status in the shared local store; withdraws active state on failure. */
async function refreshLocalSharing(): Promise<LanSharingStatus | null> {
    const seq = ++localSharingSeq
    if (state.localSharingStatus === 'idle') updateState({ localSharingStatus: 'loading' })
    try {
        const next = await fetchLocalLanSharing()
        if (seq !== localSharingSeq) return null
        updateState({ localSharing: next, localSharingStatus: 'ready' })
        return next
    } catch {
        if (seq !== localSharingSeq) return null
        updateState({ localSharing: null, localSharingStatus: 'failed' })
        return null
    }
}

/**
 * Unified refresh for local machine state (descriptor, links, sharing, tokens) shared by
 * EnvironmentSwitcher and EnvironmentLinksCard.
 */
export async function refreshLocalMachines(): Promise<void> {
    const seq = ++localMachinesSeq
    const descSeq = ++localDescriptorSeq
    updateState({
        localMachinesLoading: true,
        ...(state.localDescriptorStatus === 'idle' ? { localDescriptorStatus: 'loading' as const } : {}),
    })
    const [descriptorResult] = await Promise.allSettled([
        fetchEnvironmentDescriptor(null),
        refreshLocalLinks({ recordError: true }),
        refreshLocalSharing(),
        refreshLocalTokens(),
    ])
    if (descSeq === localDescriptorSeq) {
        if (descriptorResult.status === 'fulfilled') {
            updateState({ localDescriptor: descriptorResult.value, localDescriptorStatus: 'ready' })
        } else {
            updateState({ localDescriptorStatus: 'failed' })
        }
    }
    if (seq === localMachinesSeq) {
        updateState({ localMachinesLoading: false })
    }
}

/** Direct local sharing update from a confirmed enable/disable, surviving card unmount. */
export function setLocalSharing(next: LanSharingStatus) {
    localSharingSeq += 1
    updateState({
        localSharing: next,
        localSharingStatus: 'ready',
    })
}

/** Direct local token revoke update, surviving card unmount and retiring older listings. */
export function applyLocalTokenRevoked(token: PeerToken) {
    localTokensSeq += 1
    const id = token.token_id
    const prev = state.localTokens
    const localTokens = prev.some((row) => row.token_id === id)
        ? prev.map((row) => (row.token_id === id ? { ...row, revoked: true } : row))
        : [...prev, { ...token, revoked: true }]
    updateState({ localTokens })
}

/** Snapshot of local link versions seen before `sent`, for race-safe local link adds. */
export function localLinksSeenBefore(sent: number): EnvironmentLink[] {
    return localLinkTracker.seenBefore(sent)
}

/** Direct local link add update with race safety, notifying the switcher immediately. */
export function applyLocalLinkAdded(
    created: EnvironmentLink,
    sent: number,
    before: EnvironmentLink[],
    skipBootstrapRefresh = false,
) {
    const next = localLinkTracker.applyAdded(state.links, created, sent, before)
    if (!next) {
        notifyEnvironmentLinksChanged(undefined, skipBootstrapRefresh)
        return
    }
    notifyEnvironmentLinksChanged(() => next, skipBootstrapRefresh)
}

/** Direct local link removal update with race safety, notifying the switcher immediately. */
export function applyLocalLinkRemoved(removed: EnvironmentLink, skipBootstrapRefresh = false) {
    recordConfirmedLinkRemoval(null, removed)
    const next = localLinkTracker.applyRemoved(state.links, removed)
    updateState({ linksLoaded: false })
    notifyEnvironmentLinksChanged(() => next, skipBootstrapRefresh)
}

/** Reconciles local links when a removal check finds the confirmed link already replaced or gone. */
export function applyLocalLinkSuperseded(ticket: number, latest: EnvironmentLink[], oldLink: EnvironmentLink, replacement?: EnvironmentLink) {
    const previous = state.links
    const { links, acceptedLatest } = localLinkTracker.applySuperseded(previous, ticket, latest, oldLink, replacement)
    updateState({
        links,
        ...(acceptedLatest ? { linksLoaded: true, ...(localLinksErrorTicket < ticket ? { linksError: null } : {}) } : {}),
    })
    dropRemovedDestination(previous)
}

function handleWindowFocus() {
    if (document.hidden) return
    if (localMachinesListeners > 0 && state.activeEnvironmentId === null) {
        void refreshLocalMachines()
    } else if (bootstrapListeners > 0) {
        void refreshLocalEnvironments()
    }
}

function handleLinksChanged() {
    if (suppressBootstrapLinksRefresh) return
    void refreshLocalEnvironments()
}

function syncFocusListener() {
    const needed = bootstrapListeners > 0 || localMachinesListeners > 0
    if (needed && !focusListening) {
        window.addEventListener('focus', handleWindowFocus)
        focusListening = true
    } else if (!needed && focusListening) {
        window.removeEventListener('focus', handleWindowFocus)
        focusListening = false
    }
    const wantLinksChanged = bootstrapListeners > 0
    if (wantLinksChanged && !linksChangedListening) {
        window.addEventListener(ENVIRONMENT_LINKS_CHANGED_EVENT, handleLinksChanged)
        linksChangedListening = true
    } else if (!wantLinksChanged && linksChangedListening) {
        window.removeEventListener(ENVIRONMENT_LINKS_CHANGED_EVENT, handleLinksChanged)
        linksChangedListening = false
    }
}

/**
 * Registers a single shared window.focus refresh listener for EnvironmentBootstrap and/or the
 * active local Machines card so focusing the window refreshes once without duplicate fetches.
 */
export function registerLocalRefreshListener(kind: 'bootstrap' | 'machines'): () => void {
    if (kind === 'bootstrap') bootstrapListeners += 1
    else localMachinesListeners += 1
    syncFocusListener()
    return () => {
        if (kind === 'bootstrap') bootstrapListeners = Math.max(0, bootstrapListeners - 1)
        else localMachinesListeners = Math.max(0, localMachinesListeners - 1)
        syncFocusListener()
    }
}

/** Resolves once no change made in Settings leaves the row switch `seq` awaits in doubt, or another switch came first. */
function listingSettles(seq: number) {
    return new Promise<void>((resolve) => {
        const settled = () => !unconfirmed || seq !== switchSequence
        if (settled()) return resolve()
        const stop = subscribeActiveEnvironment(() => {
            if (!settled()) return
            stop()
            resolve()
        })
    })
}

/** Shows the mounted environment again as its own last check left it, without remounting it. */
function showActiveEnvironment() {
    updateState({ selectedEnvironmentId: state.activeEnvironmentId, ...state.activeCheck })
}

/**
 * Mounts `environmentId` in place of the current workspace once its open editors allow leaving, unless a newer
 * switch came first. While they hold the switch the current workspace stays mounted, though no longer the one chosen,
 * so what waits to show in it waits on; approving later commits once, and cancelling shows it again.
 */
function commitEnvironment(seq: number, environmentId: string | null, check: Check, onActivated?: () => void): boolean {
    let committed: boolean | null = null
    const live = () => committed === null && seq === switchSequence
    const mount = () => {
        committed = true
        // Checks of the environment mounted until now, even this same one, find nothing for this mount.
        outdated = reverifySequence
        reverifying = false
        // Update activeEnvironmentId before wiping stores so any store subscription sees the new environment,
        // then notify React listeners once stores are clean so the remounted subtree starts fresh.
        state = { ...state, activeEnvironmentId: environmentId, selectedEnvironmentId: environmentId, activeCheck: check, ...check }
        resetHandler?.(environmentId)
        emit()
        onActivated?.()
    }
    const cancel = () => {
        committed = false
        showActiveEnvironment()
    }
    requestNavigation(() => {
        if (committed !== null || seq !== switchSequence) return
        if (!unconfirmed) return mount()
        // Approved while a change made in Settings leaves the destination's row in doubt: once a listing shows that row,
        // open editors are asked again, as edits made meanwhile are theirs.
        committed = false
        void listingSettles(seq).then(() => {
            if (seq === switchSequence) commitEnvironment(seq, environmentId, check, onActivated)
        })
    }, () => {
        if (committed !== null || seq !== switchSequence) return
        cancel()
    }, { live })
    if (committed === null && seq === switchSequence) updateState({ selectedEnvironmentId: environmentId, ...overStalePage(check) })
    return committed === true
}

/**
 * Records what a check of the mounted environment found, showing it unless another environment is chosen. One that got
 * no conclusive answer, such as a gateway's while the peer is down, leaves a final failure as it was, so the workspace
 * and its live connection stay closed until a check passes or the user switches environments.
 */
function applyActiveCheck(found: Check) {
    const check = overStalePage(found)
    if (check.status === 'unreachable' && isFinalCheck(state.activeCheck)) return
    updateState(state.selectedEnvironmentId === state.activeEnvironmentId ? { activeCheck: check, ...check } : { activeCheck: check })
}

/**
 * Switches the workspace to `environmentId` (`null`: this machine). A linked environment is checked first while the
 * current workspace stays mounted; a failed check hides it, keeping its edits, until the user retries or returns. One
 * that failed its own check stays hidden while another is checked.
 */
export async function selectEnvironment(
    environmentId: string | null,
    options?: { onActivated?: () => void; link?: EnvironmentLink },
): Promise<boolean> {
    const seq = ++switchSequence
    // The link Settings switches to names it in the switcher and remote guidance, though their listing lacks it. One
    // their listing shows otherwise may be newer or older than it: their listing, reloaded alongside its check, tells.
    const link = options?.link
    const listed = state.links.find((entry) => entry.environment_id === environmentId)
    if (link && !listed) updateState({ links: [...state.links, link] })
    unconfirmed = Boolean(link && listed && !sameLink(link, listed))
    if (unconfirmed) void refreshLocalEnvironments()
    destination = link ?? listed
    const active = state.activeEnvironmentId
    if (environmentId === active && (state.selectedEnvironmentId !== active || state.status === 'ready')) {
        showActiveEnvironment()
        if (state.status === 'ready') options?.onActivated?.()
        return state.status === 'ready'
    }
    if (environmentId === null) return commitEnvironment(seq, null, READY_LOCAL, options?.onActivated)

    // Retrying the mounted environment keeps it hidden behind its error until the check passes.
    // The versions shown are the destination's own, once its check finds them, not those of the one mounted; this
    // Spark's own mismatch shows meanwhile.
    if (environmentId !== active) updateState({ selectedEnvironmentId: environmentId, ...overStalePage({ status: 'checking', error: null, remoteDescriptor: null }) })
    const since = reverifySequence
    const found = await checkRemoteEnvironment(environmentId).catch((error: unknown) => unreachable(errorText(error)))
    await listingSettles(seq)
    if (seq !== switchSequence) return false
    // An automatic check sent after this Retry that concluded first, such as one finding the link gone, decides.
    if (environmentId === active && outdated > since) return false
    const check = overStalePage(found)
    if (environmentId === active && check.status !== 'unreachable') {
        // A Retry's conclusive check outdates the mounted environment's automatic ones still running, as one sent with
        // a credential pairing again since replaced. One with no conclusive answer leaves theirs to land, such as a
        // refused credential.
        outdated = reverifySequence
        reverifying = false
    }
    if (environmentId === active || check.status !== 'ready') {
        if (environmentId === active) applyActiveCheck(check)
        else updateState(check)
        if (check.status === 'ready') options?.onActivated?.()
        return check.status === 'ready'
    }
    return commitEnvironment(seq, environmentId, check, options?.onActivated)
}

export function retrySelectedEnvironment(): Promise<boolean> {
    return selectEnvironment(state.selectedEnvironmentId)
}

/**
 * Checks the mounted linked environment again, as when its live connection fails or opens again after failing: one
 * that was upgraded, re-paired as another environment or revoked this Spark's credential hides its workspace behind the
 * gate at once. A switch elsewhere carries on: the gate shows its check, and a return from it shows this error. One
 * an outage's check found unreachable comes back once a later check passes.
 * Resolves whether the mounted environment passed, or `null` with no answer. A failing connection's checks run one at a
 * time; a `fresh` one, for a connection that opened again, starts anew, and what it concludes outdates any still running.
 */
export async function reverifyActiveEnvironment(fresh = false): Promise<boolean | null> {
    const environmentId = state.activeEnvironmentId
    if (environmentId === null) return true
    // A final error stays until Retry or Return. One found unreachable is checked again, which can find it final while
    // no connection opens.
    if (isFinalCheck(state.activeCheck) && !fresh) return false
    if (reverifying && !fresh) return null
    const seq = ++reverifySequence
    reverifying = true
    let check: Check
    try {
        check = await checkRemoteEnvironment(environmentId)
    } catch {
        return null
    } finally {
        if (seq === reverifySequence) reverifying = false
    }
    // A newer check decides, apart from a final failure found here, which stands unless it was outdated: a newer one
    // that gets no conclusive answer leaves it to take effect.
    if (seq <= outdated || state.activeEnvironmentId !== environmentId || (seq !== reverifySequence && !isFinalCheck(check))) return null
    // A final error shown meanwhile, such as the link found gone, stays though this check, sent before it, passes.
    if (check.status === 'ready' && isFinalCheck(state.activeCheck)) return false
    if (check.status !== 'unreachable') outdated = seq
    applyActiveCheck(check)
    return check.status === 'ready'
}

export function subscribeActiveEnvironment(listener: () => void) {
    listeners.add(listener)
    return () => {
        listeners.delete(listener)
    }
}

export function useActiveEnvironment(): ActiveEnvironmentState {
    return useSyncExternalStore(subscribeActiveEnvironment, getActiveEnvironmentState, getActiveEnvironmentState)
}

export function resetActiveEnvironmentForTests() {
    switchSequence += 1
    refreshSequence += 1
    localDescriptorSeq += 1
    localSharingSeq += 1
    localTokensSeq += 1
    localMachinesSeq += 1
    localLinksErrorTicket = 0
    localLinkTracker.reset()
    confirmedRemovals.length = 0
    outdated = reverifySequence
    reverifying = false
    unconfirmed = false
    bootstrapListeners = 0
    localMachinesListeners = 0
    suppressBootstrapLinksRefresh = false
    syncFocusListener()
    state = { ...INITIAL_STATE }
    emit()
}
