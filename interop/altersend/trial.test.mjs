// Run inside the pinned core package, with its own Vitest config and Node aliases.
import { spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterAll, beforeAll, it } from 'vitest'
import DHT from 'hyperdht'
import createTestnet from 'hyperdht/testnet.js'
import { TransferOrchestrator } from './src/worklet/transfer/orchestrator'

let network
beforeAll(async () => {
  network = await createTestnet(5)
  DHT.BOOTSTRAP.splice(0, DHT.BOOTSTRAP.length, ...network.bootstrap)
}, 15000)
afterAll(async () => network?.destroy())

function check(ok, stage) {
  if (!ok) throw Error(stage)
}

it.each(['receive', 'send', 'wrong', 'cancel', 'cut'])('Rust %s', async mode => {
  const report = line => appendFileSync(process.env.RESULTS, mode + '  ' + line + '\n')
  const dir = mkdtempSync(join(tmpdir(), 'trial-'))
  const rust = join(dir, 'rust')
  mkdirSync(rust)
  const sending = mode === 'receive' || mode === 'wrong'
  const interrupted = mode === 'cut' || mode === 'cancel'
  const sizes = interrupted ? [8 * 1024 * 1024] : [0, 65536, 65537, 4 * 1024 * 1024 + 17]
  const names = sizes.map((_, i) => 'file-' + i + '.bin')
  const paths = names.map(name => join(dir, name))
  const topic = () => randomBytes(32).toString('hex')
  const ready = Promise.withResolvers()
  const receipt = Promise.withResolvers()
  const receipts = new Set()
  let connected = false
  let direct = false
  let partial = false
  const app = new TransferOrchestrator(event => {
    if (event.type === 'transfer-ready') ready.resolve(event.files)
    if (event.state === 'peer-connected') connected = true
    if (event.state === 'connection-type') direct = event.connectionType === 'direct'
    if (event.state === 'peer-downloaded') {
      receipts.add(event.fileId)
      if (receipts.size === sizes.length) receipt.resolve()
    }
    if (event.state === 'download-progress' && event.bytesTransferred > 0 &&
        event.bytesTransferred < sizes[0] && !partial) {
      partial = true
      if (mode === 'cut') app.swarm.sessions[0].socket.destroy()
    }
  }, dir)
  let child
  try {
    await app.initDeviceSecret({ mode: 'managed', secret: null })
    const relay = await app.setRelayConfig({ enabled: false })
    check(!relay.enabled && !relay.keyCount && !(await app.canSeed()), 'external services')
    names.forEach((name, i) => writeFileSync(join(sending ? dir : rust, name), randomBytes(sizes[i])))
    const code = sending ? (await app.host()).topic : topic()
    if (sending) {
      const share = await app.shareFiles(paths.map(path => ({ path })))
      check(share.acceptedFiles === sizes.length, 'share')
      await app.swarm.swarm.flush()
    }
    child = spawn(process.env.TRIAL_BIN, [mode, String(network.bootstrap[0].port), rust, ...names])
    const closed = once(child, 'close')
    child.stdin.end((mode === 'wrong' ? topic() : code) + '\n')
    let digest = ''
    child.stdout.on('data', data => { digest += data })
    const success = closed.then(([status]) => check(status === 0, 'Rust exit'))
    if (mode === 'wrong') {
      await success
      check(!connected && !app.swarm.peerCount, 'different code connected')
      report('PASS different code stayed disconnected')
      return
    }
    const transfer = async () => {
      if (sending) {
        await receipt.promise
      } else {
        await app.join(code)
        const offers = await ready.promise
        check(offers.length === sizes.length, 'offer count')
        const downloads = offers.map(file => {
          const i = names.indexOf(file.name)
          check(i >= 0 && file.size === sizes[i], 'offer')
          return { ...file, fileId: file.id, targetPath: paths[i] }
        })
        // Two clicks can issue another request while the first drive is busy.
        const batches = interrupted ? [downloads] : [downloads.slice(0, 2), downloads.slice(2)]
        const results = await Promise.all(batches.map(batch => app.downloadFiles(batch)))
        const files = results.flatMap(result => result.files)
        if (interrupted) {
          check(partial && !files[0].ok && !existsSync(paths[0]), 'published incomplete file')
          check(files[0].message === (mode === 'cut' ? 'Peer disconnected' : 'Cancelled'), 'stop reason')
        } else check(files.length === sizes.length && files.every(f => f.ok), 'receive')
      }
    }
    await Promise.all([success, transfer()])
    check(direct, 'expected direct connection')
    if (interrupted) report('PASS stopped after partial progress, no final file')
    else {
      const expected = paths.map(path => createHash('sha256').update(readFileSync(path)).digest('hex'))
      check(expected.join('\n') === digest.trim(), 'SHA-256')
      report('PASS direct, both proofs, four receipts and matching SHA-256')
    }
  } finally {
    child?.kill()
    await app.destroy()
    rmSync(dir, { recursive: true, force: true })
  }
}, 60000)
