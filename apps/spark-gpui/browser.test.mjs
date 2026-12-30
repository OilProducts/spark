import assert from 'node:assert/strict'
import test from 'node:test'
import { begin, describe, editor, field, mount, parse, sync, unmount, watch } from './src/browser.mjs'

test('links use the shipping view names and distinguish project, item and machine', () => {
    assert.equal(parse('#/home').view, 'chats')
    assert.equal(parse('#/roles/artist?project=%2FAtlas').project, '/Atlas')
    assert.equal(parse('#/roles/artist').view, 'project')
    assert.deepEqual(parse('#/missions/print'), { view: 'chats', id: 'print', project: null, env: null })
    assert.equal(parse('#/missions/%ZZ'), null)
    assert.equal(parse('#/unknown'), null)
    assert.equal(parse('#/roles/artist?project='), null)
    assert.equal(parse('#/missions/print?project='), null)
    assert.deepEqual(parse('#/triggers/print?project='), { view: 'triggers', env: null })
    assert.deepEqual(parse('#/triggers/print%20run?project=%2FA%26B&env=studio'), {
        view: 'triggers', id: 'print run', project: '/A&B', env: 'studio',
    })
})

test('history waits for links, keeps chat selection in place and never switches machines', () => {
    const entries = []
    let navigate
    globalThis.location = { hash: '#/missions/a?project=%2FAtlas' }
    globalThis.addEventListener = (_, fn) => { navigate = hash => { location.hash = hash; fn() } }
    globalThis.history = {
        pushState: (state, _, hash) => entries.push([state.spark, hash]),
        replaceState: (state, _, hash) => { entries[entries.length - 1] = [state.spark, hash] },
    }
    entries.push(null)
    watch(() => {})
    const chat = { view: 'chats', project: '/Atlas', id: 'a', env: null }
    assert.deepEqual(JSON.parse(sync('overview')), chat)
    assert.deepEqual(JSON.parse(sync('overview')), chat)
    sync('chats', null, '/Atlas', 'a', true)
    assert.deepEqual(entries, [[chat, '#/chats']])
    sync('chats', null, '/Atlas', 'b')
    assert.equal(entries[0][0].id, 'b')
    sync('triggers')
    sync('triggers', null, '/A&B', 'print run')
    assert.equal(entries[2][1], '#/triggers/print%20run?project=%2FA%26B')
    navigate('#/board')
    assert.equal(JSON.parse(sync('triggers', null, '/A&B', 'print run')).view, 'board')
    sync('overview') // User chose another view while the link waited for projects.
    assert.equal(sync('overview'), undefined)
    navigate('#/chats?env=studio')
    assert.equal(sync('overview'), undefined)
    sync('chats', null, '/Atlas', 'b')
    assert.deepEqual(entries.map(([, hash]) => hash), [
        '#/chats', '#/triggers', '#/triggers/print%20run?project=%2FA%26B', '#/overview', '#/chats',
    ])

    navigate('#/settings')
    assert.deepEqual(JSON.parse(sync('chats', null, '/Atlas', 'b')), { view: 'settings', env: null })
    sync('settings', null, undefined, undefined, true)
    assert.equal(entries.at(-1)[1], '#/settings')
    assert.equal(sync('settings'), undefined)

    // Back cancels a lookup. Returning to Machines is part of Back, not a user move.
    navigate('#/overview')
    assert.equal(JSON.parse(sync('settings')).view, 'overview')
    sync('overview', null, undefined, undefined, true)
    assert.equal(entries.at(-1)[1], '#/overview')
})

function panelDocument(t) {
    const element = () => {
        const attrs = new Map()
        return {
            inert: false,
            dataset: {},
            addEventListener() {},
            closest: () => null,
            get isConnected() { return !!this.parentNode },
            after(node) {
                const siblings = this.parentNode.children
                siblings.splice(siblings.indexOf(this) + 1, 0, node)
                node.parentNode = this.parentNode
            },
            remove() {
                const siblings = this.parentNode.children
                siblings.splice(siblings.indexOf(this), 1)
                this.parentNode = null
            },
            focus() {
                document.activeElement = this
                this.onfocus?.()
            },
            getAttribute: key => attrs.get(key),
            setAttribute: (key, value) => attrs.set(key, String(value)),
            removeAttribute: key => attrs.delete(key),
        }
    }
    const button = element(), textarea = element(), close = element()
    const access = { contains: node => node === button }
    const modal = {
        contains: node => node === close,
        get hidden() { return this.closed ?? true },
        set hidden(value) {
            if (value) assert.equal(document.activeElement, textarea)
            this.closed = value
        },
    }
    const controls = {
        children: [],
        prepend(node) {
            this.children.unshift(node)
            node.parentNode = this
        },
    }
    const messages = {
        children: [],
        insertBefore(node) {
            node.remove()
            this.children.push(node)
            node.parentNode = this
        },
    }
    globalThis.document = {
        createElement: element,
        querySelector: () => textarea,
        getElementById: id => ({ access, controls, messages, 'dialog-controls': modal })[id],
    }
    t.after(() => { delete globalThis.document })
    begin()
    return { button, textarea, close, access, modal, controls }
}

test('panel state, masked focus and modal isolation follow the GPUI frame', t => {
    const { button, textarea, close, access, modal } = panelDocument(t)
    describe(button, 'Allow', false, false, null, false)
    assert.equal(button.getAttribute('aria-pressed'), 'false')
    describe(button, 'Projects', true, false, null, null, true)
    assert.equal(button.disabled, true)
    assert.equal(button.getAttribute('aria-pressed'), undefined)
    assert.equal(button.getAttribute('aria-expanded'), 'true')

    const proxy = mount('textbox', null, click => {
        if (click) field(proxy, 'Code', true, true, true, false, false)
    })
    field(proxy, 'Code', false, true, true, false, false)
    assert.match(proxy.getAttribute('aria-label'), /Code.*masked/)
    t.mock.method(globalThis, 'queueMicrotask', () => {})
    proxy.onclick()
    assert.equal(document.activeElement, textarea)
    assert.equal(proxy.hidden, true)
    assert.equal(textarea.getAttribute('aria-label'), proxy.getAttribute('aria-label'))
    field(proxy, 'Instructions', true, false, false, true, true)
    assert.equal(textarea.getAttribute('aria-label'), 'Instructions')
    assert.equal(textarea.getAttribute('aria-readonly'), 'true')
    for (const open of [true, false]) {
        document.activeElement = open ? button : close
        editor(null, false, open)
        assert.equal(document.activeElement, textarea)
        assert.equal(access.inert, open)
        assert.equal(textarea.inert, false)
        assert.equal(modal.hidden, !open)
    }
})

test('new controls follow render order without moving the focused control', t => {
    const { controls } = panelDocument(t)
    const a = mount('textbox')
    field(a, 'A', false, true, false, false, false)
    const c = mount('button')
    describe(c, 'C', false, true)
    assert.equal(document.activeElement, c)

    begin()
    field(a, 'A', false, true, false, false, false)
    describe(mount('button'), 'Transcript', false, false, 1)
    const b = mount('button')
    describe(b, 'B', false, false)
    assert.equal(document.activeElement, c)
    describe(c, 'C', false, true)
    assert.deepEqual(controls.children, [a, b, c])
    assert.equal(document.activeElement, c)

    begin()
    field(a, 'A', false, true, false, false, false)
    unmount(a)
    const first = mount('button')
    describe(first, 'First', false, false)
    assert.deepEqual(controls.children, [first, b, c])
    assert.equal(document.activeElement, c)
})
