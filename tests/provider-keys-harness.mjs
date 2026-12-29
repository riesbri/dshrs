// Opt-in pinned-Harness suite for `/providers` actions on catalog providers,
// and for clearing fields of inherited models.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/provider-keys-harness.mjs
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { openHarness, profileDocument, scratch, seedInheritedBundle, seedProfile, skip } from './pinned-harness.mjs'

const OLD = 'sk-synthetic-old-0001'
const NEW = 'sk-synthetic-new-0002'
const gateway = (extra = {}) => ({
  displayName: 'GW', api: 'openai-completions', baseURL: 'http://127.0.0.1:9/v1',
  models: [{ id: 'mock/alpha' }], apiKeyEnv: 'GW_API_KEY', ...extra,
})

async function open(t, seed, options = {}) {
  const root = scratch()
  seed(root)
  const harness = await openHarness(root, { provider: 'gw', model: 'mock/alpha', env: { GW_API_KEY: OLD }, ...options })
  t.after(() => harness.close())
  const call = (method, params) => harness.bridge.request(`providers/${method}`, params)
  const row = async provider => (await call('list')).rows.find(entry => entry.provider === provider)
  return { root, call, row }
}
const stored = root => {
  const file = path.join(root, 'dsh/.credentials.yaml')
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : ''
}

test('a shared key changes only for the providers that were shown', { skip }, async t => {
  const { root, call, row } = await open(t, root => seedProfile(root, {
    gw: gateway({ apiKeyEnv: 'OPENAI_API_KEY' }), openai: { apiKeyEnv: 'OPENAI_API_KEY' },
  }), { env: {} })
  assert.deepEqual((await row('openai')).sharedWith, ['gw'])
  assert.deepEqual((await row('gw')).sharedWith, ['openai'])
  assert.deepEqual((await call('custom/describe', { provider: 'gw' })).route.sharedWith, ['openai'])
  await assert.rejects(call('set-key', { provider: 'openai', key: NEW }), /gw also use this key/)
  await assert.rejects(call('set-key', { provider: 'openai', key: NEW, sharedWith: ['other'] }), /gw also use this key/)
  assert.equal(stored(root).includes(NEW), false)
  await call('set-key', { provider: 'openai', key: NEW, sharedWith: ['gw'] })
  assert.ok(stored(root).includes(NEW))
  await assert.rejects(call('clear-key', { provider: 'openai' }), /gw also use this key/)
  assert.ok(stored(root).includes(NEW))
  await call('clear-key', { provider: 'openai', sharedWith: ['gw'] })
  assert.equal(stored(root).includes(NEW), false)
  // The reference a provider would be given may already belong to another.
  assert.deepEqual((await row('groq')).sharedWith, [])
})

test('a key that would take over another provider’s reference is refused', { skip }, async t => {
  const { call, row } = await open(t, root => seedProfile(root, { gw: gateway({ apiKeyEnv: 'GROQ_API_KEY' }) }), { env: {} })
  assert.deepEqual((await row('groq')).sharedWith, ['gw'])
  await assert.rejects(call('set-key', { provider: 'groq', key: NEW }), /gw also use this key/)
  assert.equal((await row('groq')).state, 'dormant')
})

test('a provider that finds its key by itself counts as sharing it', { skip }, async t => {
  const { root, call, row } = await open(t, root => seedProfile(root, {
    gw: gateway({ apiKeyEnv: 'GROQ_API_KEY' }), gem: gateway({ apiKeyEnv: 'GEMINI_API_KEY' }), groq: {}, google: {},
  }), { env: {} })
  assert.equal((await row('groq')).credentialRef, undefined)
  assert.deepEqual((await row('gw')).sharedWith, ['groq'])
  assert.deepEqual((await row('gem')).sharedWith, ['google'], 'GEMINI_API_KEY, not the derived GOOGLE_API_KEY')
  const { revision, route } = await call('custom/describe', { provider: 'gw' })
  assert.deepEqual(route.sharedWith, ['groq'])
  const ask = await call('custom/save', { mode: 'edit', provider: 'gw', revision, fields: {}, key: NEW })
  assert.equal(ask.outcome, 'needs-confirmation')
  assert.deepEqual(ask.confirm.sharedWith, ['groq'])
  assert.equal(stored(root).includes(NEW), false)
  const saved = await call('custom/save', { mode: 'edit', provider: 'gw', revision, fields: {}, key: NEW, confirmed: ask.confirm })
  assert.equal(saved.outcome, 'saved')
  await assert.rejects(call('clear-key', { provider: 'gw', expectRef: 'GROQ_API_KEY' }), /groq also use this key/)
  await call('clear-key', { provider: 'gw', expectRef: 'GROQ_API_KEY', sharedWith: ['groq'] })
  assert.equal(stored(root).includes(NEW), false)
})

test('actions say what did not happen', { skip }, async t => {
  const { root, call, row } = await open(t, root => seedProfile(root, {
    gw: gateway(), openai: { apiKeyEnv: 'OPENAI_API_KEY' },
  }), { env: { GW_API_KEY: OLD, OPENAI_API_KEY: OLD } })
  await assert.rejects(call('clear-key', { provider: 'openai' }), /OPENAI_API_KEY is still set outside .*\(env\)/)

  assert.match((await call('activate', { provider: 'openai' })).message, /already in your/)
  assert.equal((await row('openai')).credentialRef, 'OPENAI_API_KEY', 'activating again erases nothing')

  const file = path.join(root, 'dsh/.credentials.yaml')
  fs.writeFileSync(file, 'version: 1\nrefs: {}\n')
  fs.chmodSync(file, 0o644)
  await assert.rejects(call('set-key', { provider: 'groq', key: NEW }), error => {
    assert.match(error.message, /groq now reads GROQ_API_KEY, but the key was not stored/)
    return !error.message.includes(NEW)
  })
  assert.equal((await row('groq')).credentialRef, 'GROQ_API_KEY')
})

test('an inherited provider is not reported as removed, and its models keep their own values', { skip }, async t => {
  const { root, call, row } = await open(t, root => seedInheritedBundle(root, {
    gw: gateway({ models: [
      { id: 'a', name: 'Alpha', contextWindow: 1000, maxTokens: 10 },
      { id: 'b', name: 'Bee', contextWindow: 200000, maxTokens: 20 },
    ] }),
    groq: { displayName: 'Org Groq', apiKeyEnv: 'ORG_GROQ' },
  }), { model: 'b' })
  const before = profileDocument(root)
  await assert.rejects(call('deactivate', { provider: 'groq' }), /inherited configuration layer/)
  assert.equal(profileDocument(root), before)
  assert.notEqual((await row('groq')).state, 'dormant')

  const save = (revision, models) =>
    call('custom/save', { mode: 'edit', provider: 'gw', revision, fields: {}, models })
  let { revision } = await call('custom/describe', { provider: 'gw' })
  // Cleared in the inherited list, and again after a removal has moved the indexes.
  let saved = await save(revision, [{ id: 'a', from: 'a', patch: { name: null } }, { id: 'b', from: 'b', patch: {} }])
  assert.deepEqual(saved.route.models.map(model => [model.id, model.name, model.contextWindow]),
    [['a', undefined, 1000], ['b', 'Bee', 200000]])
  saved = await save(saved.revision, [{ id: 'b', from: 'b', patch: {} }])
  saved = await save(saved.revision, [{ id: 'b2', from: 'b', patch: { name: null, contextWindow: null } }])
  assert.equal(saved.outcome, 'saved')
  const [model, ...rest] = saved.route.models
  assert.deepEqual(rest, [])
  assert.equal(model.id, 'b2')
  assert.equal(model.name, undefined)
  assert.equal(model.contextWindow, undefined)
  assert.equal(model.maxTokens, 20, 'a field that was not cleared stays')
})
