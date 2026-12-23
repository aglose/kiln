// Fetches an entry of the GitHub cache with kilnlib/home.py. It asks for it the way actions/cache does.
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
    const version = require('crypto').createHash('sha256').update([...lines(e.KILN_PATH), 'zstd-without-long', '1.0'].join('|')).digest('hex')
    const r = await fetch(new URL('/twirp/github.actions.results.api.v1.CacheService/GetCacheEntryDownloadURL', e.ACTIONS_RESULTS_URL), { method: 'POST', signal: AbortSignal.timeout(10000), headers: { 'content-type': 'application/json', authorization: 'Bearer ' + e.ACTIONS_RUNTIME_TOKEN }, body: JSON.stringify({ key: e.KILN_KEY.trim(), restore_keys: lines(e.KILN_RESTORE_KEYS), version }) })
    if (!r.ok) return no('The cache answered ' + r.status)
    found = await r.json()
  } catch (x) { return no('The cache could not be asked (' + x.name + ')') }
  if (!found.ok || !found.signed_download_url) return no('Nothing was found')
  core.setSecret(found.signed_download_url)
  const later = e.KILN_LATER === 'true' && process.platform === 'linux', stage = fs.mkdtempSync(path.join(os.homedir(), '.kiln-home-'))
  const args = ['-I', path.join(__dirname, '../kilnlib/home.py'), stage, e.GITHUB_WORKSPACE, later ? 'later' : 'now'], url = found.signed_download_url + '\n'
  const drop = () => fs.rmSync(stage, { recursive: true, force: true, maxRetries: 3 })
  if (later) {
    let dead = false; const log = fs.openSync(path.join(stage, 'log'), 'w'), p = spawn('python3', args, { detached: true, stdio: ['pipe', log, log] })
    p.on('error', () => { dead = true }); p.on('exit', () => { dead = true }); p.stdin.on('error', () => { }); p.stdin.end(url)
    for (let i = 0; i < 500 && !dead && !fs.existsSync(path.join(stage, 'started')); i++) await new Promise(r => setTimeout(r, 10))
    if (!fs.existsSync(path.join(stage, 'started'))) { try { process.kill(-p.pid, 'SIGKILL') } catch { } drop(); return no('It could not be started') }
    p.unref(); core.exportVariable('KILN_HOME', stage)
  } else {
    const p = spawnSync('python3', args, { input: url, encoding: 'utf8', timeout: 600000 }); core.info((p.stdout || '').trim()); drop()
    if (p.status !== 0) return no('That did not work')
  }
  core.info((later ? 'Fetching in the background: ' : 'Restored: ') + found.matched_key)
  core.setOutput('matched', found.matched_key); core.setOutput('hit', String(found.matched_key.toLowerCase() === e.KILN_KEY.trim().toLowerCase())); return true
}
