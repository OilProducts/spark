type EdgeRoutePoint = {
    x: number
    y: number
}

type EdgeRoute = EdgeRoutePoint[]

const EDGE_CORNER_RADIUS = 12

function isFinitePoint(point: EdgeRoutePoint | null | undefined): point is EdgeRoutePoint {
    return Boolean(
        point
        && Number.isFinite(point.x)
        && Number.isFinite(point.y),
    )
}

function arePointsEqual(a: EdgeRoutePoint, b: EdgeRoutePoint): boolean {
    return a.x === b.x && a.y === b.y
}

function isCollinear(a: EdgeRoutePoint, b: EdgeRoutePoint, c: EdgeRoutePoint): boolean {
    return (a.x === b.x && b.x === c.x) || (a.y === b.y && b.y === c.y)
}

function normalizeRoute(route: EdgeRoute | null | undefined): EdgeRoute {
    const deduped = (route ?? []).filter(isFinitePoint).reduce<EdgeRoute>((points, point) => {
        if (points.length === 0 || !arePointsEqual(points[points.length - 1], point)) {
            points.push(point)
        }
        return points
    }, [])

    if (deduped.length <= 2) {
        return deduped
    }

    const compacted: EdgeRoute = [deduped[0]]
    for (let index = 1; index < deduped.length - 1; index += 1) {
        const previous = compacted[compacted.length - 1]
        const current = deduped[index]
        const next = deduped[index + 1]
        if (!isCollinear(previous, current, next)) {
            compacted.push(current)
        }
    }
    compacted.push(deduped[deduped.length - 1])
    return compacted
}

function moveTowards(from: EdgeRoutePoint, to: EdgeRoutePoint, distance: number): EdgeRoutePoint {
    if (from.x === to.x) {
        return {
            x: from.x,
            y: from.y + Math.sign(to.y - from.y) * distance,
        }
    }

    return {
        x: from.x + Math.sign(to.x - from.x) * distance,
        y: from.y,
    }
}

function isOrthogonalTurn(previous: EdgeRoutePoint, current: EdgeRoutePoint, next: EdgeRoutePoint): boolean {
    const incomingVertical = previous.x === current.x && previous.y !== current.y
    const incomingHorizontal = previous.y === current.y && previous.x !== current.x
    const outgoingVertical = current.x === next.x && current.y !== next.y
    const outgoingHorizontal = current.y === next.y && current.x !== next.x

    return (incomingVertical && outgoingHorizontal) || (incomingHorizontal && outgoingVertical)
}

export function buildRoundedPolylinePath(route: EdgeRoute | null | undefined): string {
    const normalizedRoute = normalizeRoute(route)
    if (normalizedRoute.length === 0) {
        return ''
    }

    if (normalizedRoute.length === 1) {
        return `M ${normalizedRoute[0].x} ${normalizedRoute[0].y}`
    }

    let path = `M ${normalizedRoute[0].x} ${normalizedRoute[0].y}`
    let cursor = normalizedRoute[0]

    for (let index = 1; index < normalizedRoute.length; index += 1) {
        const current = normalizedRoute[index]
        const previous = normalizedRoute[index - 1]
        const next = normalizedRoute[index + 1]

        if (!next || !isOrthogonalTurn(previous, current, next)) {
            if (!arePointsEqual(cursor, current)) {
                path += ` L ${current.x} ${current.y}`
                cursor = current
            }
            continue
        }

        const incomingLength = Math.hypot(current.x - previous.x, current.y - previous.y)
        const outgoingLength = Math.hypot(next.x - current.x, next.y - current.y)
        const radius = Math.min(EDGE_CORNER_RADIUS, incomingLength / 2, outgoingLength / 2)

        if (radius <= 0) {
            if (!arePointsEqual(cursor, current)) {
                path += ` L ${current.x} ${current.y}`
                cursor = current
            }
            continue
        }

        const cornerEntry = moveTowards(current, previous, radius)
        const cornerExit = moveTowards(current, next, radius)

        if (!arePointsEqual(cursor, cornerEntry)) {
            path += ` L ${cornerEntry.x} ${cornerEntry.y}`
        }
        path += ` Q ${current.x} ${current.y} ${cornerExit.x} ${cornerExit.y}`
        cursor = cornerExit
    }

    return path
}
