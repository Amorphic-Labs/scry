// Run only on a fresh GitHub runner. A worktree cannot take or restore a snapshot,
// so the round trip also uses the runner's install, on its own volumes.
import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { existsSync, mkdtempSync, readFileSync, readdirSync, renameSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { isDeepStrictEqual } from "node:util";

const { chromium } = createRequire(resolve("web/apps/app/package.json"))("@playwright/test");
const tag = process.argv[2];
const alpha = tag === "v0.1.0-alpha.2";
const migrations = read(".context/migrations").trim();
const builtins = JSON.parse(read("web/apps/app/dev-data/catalog/monitors.json"));
const candidate = resolve("target/debug/scry");
const release = resolve(".context/scry");
const start = "2026-08-20T00:00:00Z";
const end = "2026-08-23T00:00:00Z";
const range = `from=${start}&to=${end}`;
const config = `[server]
idle_seconds = 2
call_lines_idle_seconds = 2
session_facts_idle_seconds = 2
session_steps_idle_seconds = 2
slow_thresholds_idle_seconds = 2
poll_ms = 200
session_poll_ms = 200
replay_batch_sessions = 3
`;
const retention = "delete_sessions_after_days = 3650\n";

function read(path) {
  return readFileSync(path, "utf8");
}

function removeKey(path) {
  const before = read(path);
  const after = before.replace(/^SCRY_SIGN_IN_KEY=.*\n/m, "");
  assert(after.length < before.length, "expected the sign-in key");
  writeFileSync(path, after);
}

async function run(browser, scenario) {
  const dir = mkdtempSync(resolve(".context", scenario));
  const install = scenario === "rollback";
  const state = process.env.XDG_STATE_HOME + "/scry";
  const secrets = (install ? state : state + "/dev") + "/secrets.env";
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
  if (!install) {
    env.SCRY_WORKTREE = scenario;
    if (alpha) removeKey(secrets);
  }

  execFileSync(resolve("target/debug/examples/upgrade-history"), [], { cwd: dir });
  const sessions = JSON.parse(read(dir + "/sessions.json"));
  const find = (harness, kind) => sessions.find(s => s.harness === harness && s.case === kind).id;
  const named = find("claude-code", "resume");
  const dropped = find("codex", "ordinary");
  const kept = find("claude-code", "ordinary");
  const expected = Object.fromEntries(sessions.map(s => [s.id, s.counts]));
  const context = await browser.newContext();
  const deleted = new Set();
  let binary, child, url, key, started, settings, previous, replaysBeforeStop, backup;
  const cli = (...args) => execFileSync(binary, args, {
    env, encoding: "utf8", timeout: 120_000, stdio: ["ignore", "pipe", "inherit"],
  }).trim();

  async function api(path, body, method = body ? "POST" : "GET", status) {
    const send = () => fetch(url + "/api/v0/" + path, {
      method, body: JSON.stringify(body), signal: AbortSignal.timeout(30_000),
      headers: { "Content-Type": "application/json", ...(key && { Authorization: "Bearer " + key }) },
    });
    let response = await send();
    // After a start or a deletion the server asks readers to wait for its usage count.
    for (let tries = 0; response.status === 503 && tries < 60; tries += 1) {
      await response.body?.cancel();
      await delay(1000 * (response.headers.get("retry-after") ?? 1));
      response = await send();
    }
    if (status) {
      await response.body?.cancel();
      return assert.equal(response.status, status, path);
    }
    if (!response.ok) throw Error(`${path} ${response.status}: ${await response.text()}`);
    return response.json();
  }

  async function until(what, check, interval = 250) {
    const deadline = Date.now() + 150_000;
    while (Date.now() < deadline) {
      assert.equal(child.exitCode, null, "scry up exited while waiting for " + what);
      if (await check()) return;
      await delay(interval);
    }
    throw Error("Timed out waiting for " + what);
  }

  function configure(build) {
    binary = build;
    key = undefined;
    // Alpha.2 has neither expiry nor the choice to keep a deleted session's usage.
    if (alpha && build === release) writeFileSync(env.SCRY_CONFIG, config);
    else if (!existsSync(env.SCRY_CONFIG) || read(env.SCRY_CONFIG) === config) {
      writeFileSync(env.SCRY_CONFIG, config + retention);
    }
  }

  function launch(build) {
    configure(build);
    url = cli("status", "--server-url");
    started = performance.now();
    child = spawn(binary, ["up"], { env, stdio: ["ignore", "ignore", "inherit"] });
  }

  function time(what) {
    console.log(scenario, binary === candidate ? "candidate" : tag, what,
      Math.round(performance.now() - started), "ms");
  }

  async function ready(cookieStatus) {
    await until("the app", async () => {
      try {
        return (await fetch(url + "/", { signal: AbortSignal.timeout(5000) })).ok;
      } catch (error) {
        if (error.cause?.code !== "ECONNREFUSED") throw error;
      }
    }, 100);
    time("app");
    if (binary === candidate || !alpha) {
      // Probe a protected route with just the browser's previous cookie, before signing in again.
      if (cookieStatus) {
        const response = await context.request.get(url + "/api/v0/monitors");
        assert.equal(response.status(), cookieStatus, "browser access after restore");
      }
      key = cli("open", "--key");
      assert.equal((await api("health")).delete_sessions_after_days, 3650);
      const auth = await context.request.post(url + "/api/v0/sign-in", { data: { key } });
      assert(auth.ok(), "browser sign-in");
    }
  }

  async function stop(signal) {
    const exit = once(child, "exit");
    if (signal) child.kill(signal);
    else cli("down");
    assert.deepEqual(await exit, signal ? [null, signal] : [0, null]);
  }

  async function totals() {
    const result = await api("query", {
      range_start: start, range_end: end,
      query: { source: "sql", parameters: [], sql: `SELECT session_id, uniqExact(llm_call_id),
        sum(input_uncached), sum(cache_read), sum(cache_write_5m), sum(cache_write_1h),
        sum(output), sum(cost_estimated_nano_usd) FROM llm_usage_lines GROUP BY session_id` },
    });
    assert.equal(result.is_truncated, false);
    return Object.fromEntries(result.rows.map(([id, ...counts]) => [id, counts.map(Number)]));
  }

  async function purge(id, drop) {
    const purge = await api("purges/sessions", {
      session_id: id, ...(binary === candidate || !alpha ? { drop_usage: drop } : {}),
    });
    await until("purge", async () => (await api("purges/" + purge.id)).ended_at);
    deleted.add(id);
    if (drop) delete expected[id];
  }

  async function customize() {
    const { monitors } = await api("monitors");
    const { id, origin, ...template } = monitors.find(m => m.name === "Daily spend");
    assert.equal(origin.kind, "builtin");
    assert.equal(template.is_enabled, false);
    const builtin = await api("monitors/" + id, { is_enabled: true }, "PATCH");
    const custom = await api("monitors", { ...template, name: "Sample spending" });
    const price = await api("prices", {
      model: "sample-model", bucket: "output", speed: "standard", service_tier: "",
      region: "", prompt_tier: "base", nano_usd_per_mtok: 123456789,
    });
    const alias = await api("model-aliases", { alias: "sample-alias", model: price.model });
    settings = { builtin, custom, price, alias };
    const page = await context.newPage();
    await page.goto(url + "/query?sql=SELECT%2017&range=1h");
    await page.waitForFunction(() => localStorage.getItem("scry.query.history")?.includes("SELECT 17"));
    await page.close();
  }

  async function verify(want) {
    let actual;
    await until("settled totals", async () => {
      actual = await totals();
      return isDeepStrictEqual(actual, want) && (await api("pipeline/links")).units_queued === 0;
    }).catch(error => {
      if (actual) assert.deepEqual(actual, want);
      throw error;
    });
    for (const id of deleted) await api("sessions/" + id, undefined, "GET", 404);
    const detail = "sessions/" + named;
    assert.equal((await api(detail)).session.title, "Rename the helper");
    const { monitors } = await api("monitors");
    // A migration can install a new definition without updating existing tenants.
    const defaults = binary === candidate ? builtins.filter(m => m.id !== settings.builtin.id) : [];
    for (const monitor of [settings.custom, settings.builtin, ...defaults]) {
      assert.deepEqual(monitors.find(m => m.id === monitor.id), monitor, monitor.name);
    }
    for (const [path, row] of [["prices", settings.price], ["model-aliases", settings.alias]]) {
      const page = await api(path + "?page_token=" + row.id + "&limit=1");
      assert.deepEqual(page.items[0], row);
    }
    const page = await context.newPage();
    await page.goto(url + "/query");
    await page.getByRole("region", { name: "Recent queries" }).getByText("SELECT 17").first().waitFor();
    await page.close();
    await checkPages(detail);
    console.log(scenario, "verified", Object.keys(actual).length, "sessions and settings");
  }

  async function checkPages(detail) {
    await api("live", undefined, "GET", 200);
    const { items } = await api(detail + "/timeline");
    const step = kind => items.find(row => row.detail.kind === kind).id;
    await api(detail + "/llm-calls/" + step("llm_call") + "/request");
    await api(detail + "/tools/" + step("tool_call") + "/content");
    for (const person of (await api("people")).items) await api("people/" + person.id);
    const { query, group_by } = settings.custom;
    await api("query", { query, group_by, range_start: start, range_end: end });
    // The candidate counts a spend metric itself, so only another metric has SQL to compile.
    const compiled = { source: "metric", metric_id: "latency.errors", value_name: null, filters: [] };
    await api("metrics/compile", binary === candidate ? { query: compiled, group_by: [] } : { query, group_by });
    const monitor = "monitors/" + settings.custom.id;
    for (const path of [
      "alerts", "attention/mutes", "harnesses", "health", "metrics", "monitors/activity",
      monitor + "/changes", monitor + "/runs", monitor + "/matches", "pipeline/history-import", "pipeline/lag",
      "purges", "quota/extra-usage", "quota/route-hint", "schema", "shared-accounts",
      detail + "/messages", detail + "/turn-costs",
    ]) await api(path);
    const ranged = ["attention/inbox", "changes", "metrics/scry.tokens", "sessions",
      "tools/error-groups", "usage/sessions", "usage/figures?bucket=1h", "usage/work?group_by=repository",
      "search?q=helper"];
    if (binary === candidate || !alpha) {
      await api("sessions/states");
      ranged.push("activity/buckets?bucket_seconds=3600", "activity/repositories",
        "activity/sessions?pixels=100", "uncounted");
    }
    for (const path of ranged) await api(path + (path.includes("?") ? "&" : "?") + range);
  }

  const replays = async () => (await api("pipeline/replays")).items;
  async function seed() {
    launch(release);
    await ready();
    await until("both histories", async () => {
      const counts = await totals();
      return counts[named] && counts[dropped] && counts[kept] &&
        (await api("pipeline/lag")).lag_rows === 0 && (await api("pipeline/links")).units_queued === 0;
    });
    await customize();
    await purge(dropped, true);
    if (!alpha) await purge(kept, false);
    previous = await totals();
    assert(!previous[dropped]);
    for (const session of sessions) {
      if (session.id !== dropped) console.log(session.harness, session.case, session.id,
        "release", JSON.stringify(previous[session.id]), "expected", JSON.stringify(session.counts));
    }
    // Alpha.2 stored no codex.previous_total on modern rollouts without usage records.
    // Recovering these calls needs the preceding records to distinguish a duplicate
    // from a new reply. Keep reporting the gap until replay can rebuild that context.
    if (alpha) delete expected[find("codex", "missing usage")];
    await verify(previous);
    replaysBeforeStop = await replays();
    await stop();
    if (install && !migrations) backup = cli("backup").split("/").at(-1);
  }

  async function upgrade({ crash, cookieStatus }) {
    const old = new Set(replaysBeforeStop.map(run => run.id));
    const newReplays = async () => (await replays()).filter(run =>
      !old.has(run.id) && ["version_bump", "all"].includes(run.trigger));
    let interrupted, progress;
    if (!install && alpha) execFileSync("just", ["services-up"], { stdio: "inherit" });
    if (crash === "migration") {
      const password = read(secrets).match(/^SCRY_CLICKHOUSE_PASSWORD=(.+)$/m)[1];
      progress = async () => {
        const response = await fetch("http://127.0.0.1:18123/?database=scry_wt_migration", {
          method: "POST", headers: { "X-ClickHouse-User": "scry", "X-ClickHouse-Key": password },
          body: "SELECT sum(statements_done) FROM migrations FINAL", signal: AbortSignal.timeout(5000),
        });
        assert(response.ok);
        return Number(await response.text());
      };
      const before = await progress();
      launch(candidate);
      await until("migration progress", async () => await progress() > before, 5);
      await stop("SIGKILL");
      interrupted = await progress();
      console.log("migration statements before and at interruption", before, interrupted);
    }
    launch(candidate);
    await ready(cookieStatus);
    if (progress) {
      const finished = await progress();
      console.log("migration statements after restart", finished);
      assert(finished > interrupted, "interruption must leave migrations unfinished");
    }
    // A release with no changed normalizer can have no automatic replay.
    if (!alpha && !(await newReplays()).length) cli("replay", "--all");
    let partial;
    if (crash === "replay") {
      await until("partial replay", async () => {
        partial = (await newReplays()).find(r => r.steps_done > 0 && r.steps_done < r.steps_total && !r.ended_at);
        return partial;
      }, 25);
      await stop("SIGKILL");
      console.log("killed during replay after", partial.steps_done, "of", partial.steps_total, "steps");
      launch(candidate);
      await ready();
    }
    await until("version replay", async () => {
      const runs = await newReplays();
      if (!runs.some(r => r.steps_done > 0) || runs.some(r => !r.ended_at)) return false;
      for (const run of runs) assert.equal(run.steps_done, run.steps_total, run.id);
      // A second run finishing must not hide a lost run or dropped pending steps.
      if (partial) assert.equal(runs.find(r => r.id === partial.id)?.steps_done, partial.steps_total);
      return true;
    });
    time("replay complete");
    await verify(expected);
  }

  try {
    console.log("starting", tag, scenario);
    await seed();
    if (install) {
      // Restore discards cursors. Keep the files out of reach so a fresh import
      // cannot hide missing data or bring back a purge the old release forgot.
      for (const home of [env.CLAUDE_CONFIG_DIR, env.CODEX_HOME]) renameSync(home, home + "-offline");
    }
    await upgrade({ crash: scenario });
    if (!install && alpha) {
      await purge(kept, false);
      await verify(expected);
      await stop();
      launch(candidate);
      await ready();
      await verify(expected);
    }
    if (install) {
      // The restored settings must lose edits made after the snapshot.
      const edited = await api("monitors/" + settings.builtin.id, { is_enabled: false }, "PATCH");
      assert.equal(edited.is_enabled, false);
    }
    await stop();
    if (install) {
      const snapshots = readdirSync(state + "/backups").filter(name => name.endsWith("-pre-migration"));
      assert.equal(snapshots.length, migrations ? 1 : 0);
      const snapshot = snapshots[0] ?? backup;
      if (alpha) removeKey(secrets);
      configure(release);
      cli("restore", snapshot);
      launch(release);
      await ready();
      await verify(previous);
      replaysBeforeStop = await replays();
      await stop();
      // Returning to alpha.2 removed the key, invalidating the first browser cookie.
      await upgrade({ cookieStatus: alpha ? 401 : 200 });
      await stop();
      // Restoring the same snapshot in this build must keep the current sign-in.
      cli("restore", snapshot, "--yes");
      if (alpha) {
        // A state folder that didn't restore the stores has no mark that keeps the release out.
        const current = read(secrets);
        renameSync(state + "/restoring", dir + "/restoring");
        removeKey(secrets);
        configure(release);
        const refused = spawnSync(binary, ["up"], { env, encoding: "utf8", timeout: 90_000 });
        assert.equal(refused.status, 1, "the release opened the restored stores");
        assert.match(refused.stderr, /migrations this binary doesn't know/);
        cli("down");
        writeFileSync(secrets, current);
        renameSync(dir + "/restoring", state + "/restoring");
      }
      await upgrade({ cookieStatus: 200 });
      await stop();
    }
  } finally {
    if (child?.exitCode === null && !child.signalCode) child.kill("SIGKILL");
    await context.close();
  }
}

assert.equal(process.env.GITHUB_ACTIONS, "true");
const browser = await chromium.launch();
try {
  if (migrations.includes("/clickhouse/") || migrations.includes("/features/")) await run(browser, "migration");
  await run(browser, "replay");
  await run(browser, "rollback");
} finally {
  await browser.close();
}
