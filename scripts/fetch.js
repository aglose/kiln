// Fetches the saved setup while the next steps of the job run. The work is done by actions/cache itself, only in a process of its own.
// -> true when it has started. Otherwise the caller fetches in the normal way.
const fs = require('fs'), os = require('os'), path = require('path'), { spawn } = require('child_process')

module.exports = async ({ core }) => {
  const e = process.env, restore = path.resolve(e.RUNNER_WORKSPACE, '..', '_actions/actions/cache/v5/dist/restore-only/index.js') // here, because action.yml names it
  if (!fs.existsSync(restore)) { core.info('actions/cache is not where it was expected'); return false }
  const dir = fs.mkdtempSync(path.join(e.RUNNER_TEMP || os.tmpdir(), 'tandoor-fetch-')), lock = path.join(dir, 'lock')
  const env = { ...e, TANDOOR_FETCH: lock, INPUT_PATH: e.TANDOOR_PATH, INPUT_KEY: e.TANDOOR_KEY, 'INPUT_RESTORE-KEYS': e.TANDOOR_RESTORE_KEYS, 'INPUT_ENABLECROSSOSARCHIVE': 'false', 'INPUT_FAIL-ON-CACHE-MISS': 'false', 'INPUT_LOOKUP-ONLY': 'false' }
  for (const k of ['INPUT_SCRIPT', 'INPUT_GITHUB-TOKEN']) delete env[k]
  for (const k of ['GITHUB_OUTPUT', 'GITHUB_STATE', 'GITHUB_ENV', 'GITHUB_PATH', 'GITHUB_STEP_SUMMARY']) { env[k] = path.join(dir, k); fs.writeFileSync(env[k], '') } // the real ones belong to the steps that run meanwhile
  let dead = false
  const p = spawn('bash', [path.join(__dirname, 'fetch.sh'), process.execPath, restore], { detached: true, stdio: 'ignore', env })
  p.on('error', () => { dead = true }); p.on('exit', () => { dead = true })
  for (let i = 0; i < 300 && !dead && !fs.existsSync(lock + '.started'); i++) await new Promise(r => setTimeout(r, 10))
  if (!fs.existsSync(lock + '.started')) { try { process.kill(-p.pid) } catch { } core.info('it could not be started'); return false }
  fs.writeFileSync(lock + '.pid', String(p.pid)); p.unref(); core.exportVariable('TANDOOR_FETCH', lock); return true
}
