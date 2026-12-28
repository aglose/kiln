// Fetches an entry of the GitHub cache with tandoorlib/home.py. It asks for it the way actions/cache does.
// -> true when that worked, or has begun in the background. In every other case the next step is actions/cache itself.
const fs = require('fs'), os = require('os'), path = require('path'), { spawn, spawnSync } = require('child_process')

module.exports = async ({ core }) => {
  const e = process.env, no = why => { core.info(why + ', so actions/cache does it'); return false }, lines = s => (s || '').split('\n').map(x => x.trim()).filter(x => x)
  if (!['linux', 'darwin'].includes(process.platform)) return no('Not Linux or a Mac')
  if (!e.ACTIONS_RESULTS_URL || !e.ACTIONS_RUNTIME_TOKEN || !e.ACTIONS_CACHE_SERVICE_V2) return no('This is not the cache of github.com')
  if (e.https_proxy || e.HTTPS_PROXY) return no('There is a proxy')
  if (spawnSync('zstd', ['--version']).status !== 0 || spawnSync('python3', ['-c', 'import sys; sys.exit(sys.version_info < (3, 9))']).status !== 0) return no('zstd or Python 3.9 is missing')
  let found
  try {
    const version = require('crypto').createHash('sha256').update([...lines(e.TANDOOR_PATH), 'zstd-without-long', '1.0'].join('|')).digest('hex')
    const r = await fetch(new URL('/twirp/github.actions.results.api.v1.CacheService/GetCacheEntryDownloadURL', e.ACTIONS_RESULTS_URL), { method: 'POST', signal: AbortSignal.timeout(10000), headers: { 'content-type': 'application/json', authorization: 'Bearer ' + e.ACTIONS_RUNTIME_TOKEN }, body: JSON.stringify({ key: e.TANDOOR_KEY.trim(), restore_keys: lines(e.TANDOOR_RESTORE_KEYS), version }) })
    if (!r.ok) return no('The cache answered ' + r.status)
    found = await r.json()
  } catch (x) { return no('The cache could not be asked (' + x.name + ')') }
  if (!found.ok || !found.signed_download_url) return no('Nothing was found')
  core.setSecret(found.signed_download_url)
  const home = e.GRADLE_USER_HOME || path.join(os.homedir(), '.gradle'), real = p => path.resolve(e.GITHUB_WORKSPACE, p.replace(/^~(?=\/|$)/, os.homedir()).replace(/[*?[].*$/, '')), used = fs.existsSync(path.join(home, 'caches/modules-2')) // files of an earlier job, or step: then the new ones are added now, as actions/cache does
  if (e.TANDOOR_LATER === 'true' && used) core.info('Gradle has already run here, so this is not left to the background')
  const later = e.TANDOOR_LATER === 'true' && process.platform === 'linux' && !used
  // It is unpacked next to where it belongs, and then only renamed. So look for a folder from which that works: not across disks, nor across the mounts of a container
  const there = p => { while (!fs.existsSync(p)) p = path.dirname(p); return fs.realpathSync(p) }
  const at = lines(e.TANDOOR_PATH).filter(p => !p.startsWith('!')).map(real), goals = [...new Set(at.flatMap(p => [p, path.join(p, 'caches'), path.join(p, 'wrapper')]).map(there))]
  let stage
  for (const d of [fs.existsSync(at[0]) ? path.dirname(there(at[0])) : there(at[0]), there(at[0]), os.homedir()]) {
    let s
    try {
      s = fs.mkdtempSync(path.join(d, '.tandoor-home-')); const probe = path.join(s, 'probe'); fs.mkdirSync(probe)
      for (const g of goals) { const x = path.join(g, path.basename(s) + '-probe'); fs.renameSync(probe, x); fs.renameSync(x, probe) }
      if (!(later && s.includes(':'))) { stage = s; break } // TANDOOR_HOME is a list
    } catch { }
    if (s) fs.rmSync(s, { recursive: true, force: true })
  }
  if (!stage) return no('It cannot simply be moved to where it belongs')
  const args = ['-I', path.join(__dirname, '../tandoorlib/home.py'), stage, e.GITHUB_WORKSPACE, later ? 'later' : 'now'], url = found.signed_download_url + '\n'
  const drop = () => { try { spawnSync('chmod', ['-R', 'u+rwX', stage]); fs.rmSync(stage, { recursive: true, force: true, maxRetries: 3 }) } catch { } }
  if (later) {
    let dead = false; const log = fs.openSync(path.join(stage, 'log'), 'w'), p = spawn('python3', args, { detached: true, stdio: ['pipe', log, log] })
    p.on('error', () => { dead = true }); p.on('exit', () => { dead = true }); p.stdin.on('error', () => { }); p.stdin.end(url)
    for (let i = 0; i < 1500 && !dead && !fs.existsSync(path.join(stage, 'started')); i++) await new Promise(r => setTimeout(r, 10))
    if (!fs.existsSync(path.join(stage, 'started'))) { try { process.kill(-p.pid, 'SIGKILL') } catch { } drop(); return no('It could not be started') }
    p.unref(); core.exportVariable('TANDOOR_HOME', e.TANDOOR_HOME ? e.TANDOOR_HOME + ':' + stage : stage)
  } else {
    const p = spawnSync('python3', args, { input: url, encoding: 'utf8', timeout: 600000 }); core.info((p.stdout || '').trim()); drop()
    if (p.status !== 0) return no('That did not work')
  }
  core.info((later ? 'Fetching in the background: ' : 'Restored: ') + found.matched_key)
  core.setOutput('matched', found.matched_key); core.setOutput('hit', String(found.matched_key.toLowerCase() === e.TANDOOR_KEY.trim().toLowerCase())); return true
}
