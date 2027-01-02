// Run only on a fresh GitHub runner: it restores into the install's own volumes, as the same host,
// as hosts that know less than the backup's, and as ones given another machine's list or the newest.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

assert.equal(process.env.GITHUB_ACTIONS, "true");
const binary = resolve("target/debug/scry");
const dir = mkdtempSync(resolve(".context", "restore-"));
const env = {
  ...process.env,
  RUST_LOG: "error",
  SCRY_CONFIG: dir + "/config.toml",
  CLAUDE_CONFIG_DIR: dir + "/claude-code",
  CODEX_HOME: dir + "/codex",
  SCRY_T3CODE_DIR: dir + "/t3code",
  SCRY_CURSOR_HOME: dir + "/cursor",
  SCRY_GEMINI_HOME: dir + "/gemini",
  GROK_HOME: dir + "/grok",
};
writeFileSync(env.SCRY_CONFIG, "[server]\nidle_seconds = 2\npoll_ms = 200\nsession_poll_ms = 200\ndelete_sessions_after_days = 3650\n");
execFileSync(resolve("target/debug/examples/upgrade-history"), [], { cwd: dir });
const ids = JSON.parse(readFileSync(dir + "/sessions.json", "utf8"));
const find = (harness, kind) => ids.find(s => s.harness === harness && s.case === kind).id;
const before = find("codex", "ordinary");
const since = find("claude-code", "ordinary");
const kept = find("claude-code", "resume");
const list = ["deleted-sessions.jsonl", "deleted-sessions.sha256"];

let state, child, url, key;
const cli = (...args) => execFileSync(binary, args, {
  env, encoding: "utf8", timeout: 300_000, stdio: ["ignore", "pipe", "inherit"],
}).trim();

// A host is a state folder: the volumes are deleted before the next one starts.
function host(name) {
  env.XDG_STATE_HOME = dir + "/" + name;
  state = env.XDG_STATE_HOME + "/scry";
  mkdirSync(state + "/backups", { recursive: true, mode: 0o700 });
}

async function api(path, body) {
  const response = await fetch(url + "/api/v0/" + path, {
    method: body ? "POST" : "GET", body: JSON.stringify(body), signal: AbortSignal.timeout(30_000),
    headers: { "Content-Type": "application/json", Authorization: "Bearer " + key },
  });
  return { status: response.status, body: await response.json() };
}

async function until(what, check) {
  const deadline = Date.now() + 180_000;
  while (Date.now() < deadline) {
    assert.equal(child.exitCode, null, "scry up exited while waiting for " + what);
    if (await check()) return;
    await delay(100);
  }
  throw Error("Timed out waiting for " + what);
}

const answers = () => fetch(url + "/", { signal: AbortSignal.timeout(5000) }).then(() => true, () => false);

// Starts scry. Its first answer must already hide every session in `hidden`.
async function start(hidden, shown) {
  url = cli("status", "--server-url");
  child = spawn(binary, ["up"], { env, stdio: ["ignore", "ignore", "inherit"] });
  await until("the first answer", answers);
  key = cli("open", "--key");
  for (const id of hidden) assert.equal((await api("sessions/" + id)).status, 404, "hidden " + id);
  for (const id of shown) {
    await until("session " + id, async () => (await api("sessions/" + id)).status === 200);
  }
}

// Starts scry, which must stop without one answer, and returns what it said.
async function refuse() {
  url = cli("status", "--server-url");
  child = spawn(binary, ["up"], { env, stdio: ["ignore", "ignore", "pipe"] });
  let said = "";
  child.stderr.setEncoding("utf8").on("data", text => { said += text; });
  const exit = once(child, "close");
  while (child.exitCode === null) {
    assert(!await answers(), "scry answers before it knows what was deleted");
    await delay(50);
  }
  await exit;
  assert.notEqual(child.exitCode, 0);
  cli("down");
  console.log(said);
  return said;
}

async function stop() {
  const exit = once(child, "exit");
  cli("down");
  assert.deepEqual(await exit, [0, null]);
}

async function purge(id) {
  const { status, body } = await api("purges/sessions", { session_id: id, drop_usage: true });
  assert.equal(status, 202);
  await until("the purge", async () => (await api("purges/" + body.id)).body.ended_at);
}

// The stores stay and the state folder is another, which is all that a moved or lost folder is.
function moveFolder(name) {
  const secrets = readFileSync(state + "/secrets.env");
  host(name);
  writeFileSync(state + "/secrets.env", secrets, { mode: 0o600 });
}

function restore(backup) {
  const plan = cli("restore", backup, "--yes");
  console.log(plan);
  return plan;
}

host("first");
await start([], [before, since, kept]);
await until("the history", async () => (await api("pipeline/lag")).body.lag_rows === 0);
await purge(before);
await stop();
const backup = cli("backup").split("/").at(-1);
const folder = state + "/backups/" + backup;
const atBackup = list.map(name => readFileSync(state + "/" + name));
const identity = readFileSync(state + "/last-deletion.json");
await start([before], [since, kept]);
await purge(since);
await stop();
const newest = list.map(name => readFileSync(state + "/" + name));
const give = pair => list.forEach((name, n) => writeFileSync(state + "/" + name, pair[n], { mode: 0o600 }));

console.log("the same host deletes again what it deleted since, without asking");
assert.doesNotMatch(restore(backup), /can't tell/);
await start([before, since], [kept]);
const opened = Date.now();
await until("the end of the restore", () => !existsSync(state + "/unknown-deletions.json") && !existsSync(state + "/before-restore"));
assert(Date.now() - opened < 30_000, "until then a backup is refused");
await stop();

// What comes back from here on comes from the backup, not from the agents' files.
for (const home of [env.CLAUDE_CONFIG_DIR, env.CODEX_HOME]) renameSync(home, home + "-offline");
const hidden = /scry keeps the restored backup's (\d+) sessions hidden: it can't tell which were deleted after/;

console.log("a fresh host shows them once a person confirms, and undo asks no more than before");
cli("down", "--delete-data", "--yes");
host("second");
cpSync(folder, state + "/backups/" + backup, { recursive: true });
restore(backup);
cli("purge", "confirm-list", "--yes");
// That answer was about no list at all, so this one needs its own.
give(atBackup);
assert.match(await refuse(), hidden);
cli("purge", "confirm-list", "--yes");
await start([before], [since, kept]);
await until("the end of the restore", () => !existsSync(state + "/unknown-deletions.json"));
assert(!existsSync(state + "/restoring"));
// From here on this list is another machine's that began as the backup's.
await purge(kept);
await stop();
const foreign = list.map(name => readFileSync(state + "/" + name));
restore(backup);
assert.match(await refuse(), /scry restore --undo/);
cli("restore", "--undo");
await start([before, kept], [since]);
await stop();

console.log("a restore and its undo in another state folder leave the restored stores asking");
restore(backup);
const backups = state + "/backups";
moveFolder("other");
cpSync(backups, state + "/backups", { recursive: true });
give(atBackup);
writeFileSync(state + "/last-deletion.json", identity, { mode: 0o600 });
cli("down");
restore(backup);
assert.match(await refuse(), hidden);
cli("restore", "--undo");
assert.match(await refuse(), hidden);

console.log("a fresh host hides the sessions whatever list it gets until a person confirms what it deletes");
cli("down", "--delete-data", "--yes");
host("third");
cpSync(folder, state + "/backups/" + backup, { recursive: true });
assert.match(restore(backup), /can't tell which sessions were deleted after/);
const count = Number((await refuse()).match(hidden)[1]);
assert(count >= ids.length - 1, `${count} of ${ids.length} sessions`);
assert(existsSync(state + "/restoring"), "an older release would open these stores");
assert.throws(() => cli("backup"), "a backup would copy the hidden sessions");
async function refuseNaming(deletes) {
  const said = await refuse();
  assert.equal(Number(said.match(hidden)?.[1]), count, "a session was deleted unasked");
  assert.match(said, deletes);
}
const one = /deletes 1 of them, the last one deleted on \d+ [A-Z][a-z]+ \d{4}\./;
give(foreign);
await refuseNaming(one);

console.log("the restored stores ask in another state folder too, until they are served");
moveFolder("moved");
give(atBackup);
writeFileSync(state + "/last-deletion.json", identity, { mode: 0o600 });
cli("down");
assert.throws(() => cli("backup"), "also before the first start here");
await refuseNaming(/deletes none of them\./);
assert.throws(() => cli("backup"), "a backup would copy the hidden sessions");
give(newest);
// As after a crash between the two files.
rmSync(state + "/restoring");
await refuseNaming(one);
assert(existsSync(state + "/restoring"), "an older release or a backup would open these stores");
cli("purge", "confirm-list", "--yes");
await start([before, since], [kept]);
await until("the end of the restore", () => !existsSync(state + "/unknown-deletions.json"));
const copy = json => JSON.parse(json).copy_id;
assert.notEqual(copy(readFileSync(state + "/last-deletion.json")), copy(identity), "it isn't the first host");
await stop();
moveFolder("served");
give(newest);
await start([before, since], [kept]);
await stop();
cli("down", "--delete-data", "--yes");
console.log("restores hide every deleted session");
