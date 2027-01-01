// Run inside the tagged core package with its own Vitest config and Node aliases.
import { spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { appendFileSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterAll, beforeAll, it } from 'vitest'
import DHT from 'hyperdht'
import createTestnet from 'hyperdht/testnet.js'
import { TransferOrchestrator } from './src/worklet/transfer/orchestrator'

const remote = process.env.TRIAL_SSH
const modes = remote ? ['receive', 'send'] : ['receive', 'send', 'wrong', 'cancel', 'cut']
let network
beforeAll(async () => {
  if (remote) return
  network = await createTestnet(5)
  DHT.BOOTSTRAP.splice(0, DHT.BOOTSTRAP.length, ...network.bootstrap)
}, 15000)
afterAll(async () => network?.destroy())

function check(ok, stage) {
  if (!ok) throw Error(stage)
}

it.each(modes)('Rust %s', async mode => {
  const report = line => appendFileSync(process.env.RESULTS, mode + '  ' + line + '\n')
  const dir = mkdtempSync(join(tmpdir(), 'trial-'))
  const path = join(dir, 'trial.bin')
  const sending = mode === 'receive' || mode === 'wrong'
  const topic = () => randomBytes(32).toString('hex')
  const ready = Promise.withResolvers()
  const receipt = Promise.withResolvers()
  let connected = false
  let direct = false
  let partial = false
  const app = new TransferOrchestrator(event => {
    if (event.type === 'transfer-ready') ready.resolve(event.files[0])
    if (event.state === 'peer-connected') connected = true
    if (event.state === 'connection-type') direct = event.connectionType === 'direct'
    if (event.state === 'peer-downloaded') receipt.resolve()
    if (event.state === 'download-progress' && event.bytesTransferred === 65536) {
      partial = true
      if (mode === 'cut') app.swarm.sessions[0].socket.destroy()
    }
  }, dir)
  let child
  try {
    report('starting worklet')
    const relay = await app.setRelayConfig({ enabled: false })
    check(!relay.enabled && !relay.keyCount && !(await app.canSeed()), 'external services')
    let code
    if (sending) {
      writeFileSync(path, randomBytes(65553))
      code = (await app.host()).topic
      check((await app.shareFiles([{ path }])).acceptedFiles === 1, 'share')
    } else {
      code = topic()
      await app.join(code)
    }
    await app.swarm.swarm.flush()
    report('announced')
    child = remote
      ? spawn('ssh', ['-T', '-o', 'BatchMode=yes', '--', remote, './altersend-trial', mode, 'public'])
      : spawn(process.env.TRIAL_BIN, [mode, String(network.bootstrap[0].port)])
    const closed = once(child, 'close')
    child.stdin.end((mode === 'wrong' ? topic() : code) + '\n')
    let digest = ''
    child.stdout.on('data', data => { digest += data })
    if (!remote) child.stderr.on('data', data => report(data.toString().trim()))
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
        await app.disconnect()
      } else {
        const file = await ready.promise
        check(file?.name === 'trial.bin' && file.size === 65553, 'offer')
        const { files: [result] } = await app.downloadFiles([
          { ...file, fileId: file.id, targetPath: path }
        ])
        if (mode === 'send') check(result.ok, 'receive')
        else {
          check(partial && !result.ok && !existsSync(path), 'published incomplete file')
          check(result.message === (mode === 'cut' ? 'Peer disconnected' : 'trial stop'), 'stop reason')
        }
      }
    }
    await Promise.all([success, transfer()])
    check(direct, 'expected direct connection')
    if (mode === 'receive' || mode === 'send') {
      check(createHash('sha256').update(readFileSync(path)).digest('hex') === digest.trim(), 'SHA-256')
      report('PASS direct, both proofs, SHA-256')
    } else report('PASS stopped after first chunk, no final file')
  } finally {
    child?.kill()
    await app.destroy()
    rmSync(dir, { recursive: true, force: true })
  }
}, 60000)
