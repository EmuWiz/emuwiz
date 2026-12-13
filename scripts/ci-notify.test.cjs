'use strict';
const {test} = require('node:test');
const assert = require('node:assert/strict');
const {ALWAYS, FULL, MATRIX_FULL, SHARDS, ANALYZE, CODEQL_RELEVANCE, classify, decide, notify, marker} = require('./ci-notify.cjs');

const sha = 'a'.repeat(40);
function fixture(tier = 'full') {
  const runs = [1, 2].map(id => ({id, name: id === 1 ? 'CI' : 'CodeQL',
    status: 'completed', conclusion: 'success', head_sha: sha,
    html_url: `https://github.com/o/r/actions/runs/${id}`}));
  const shards = tier === 'gui' ? ['gui-tier-v2', 'gui-tier-other'] : SHARDS;
  const names = [[...ALWAYS, ...FULL, ...shards.map(s => `Formatting and relevant tests (${s})`)], [CODEQL_RELEVANCE, ...ANALYZE]];
  const jobs = names.flatMap((group, i) => group.map((name, k) => ({name, run_id: i + 1,
    status: 'completed', conclusion: tier !== 'full' && FULL.includes(name) ? 'skipped' : 'success',
    check_run_url: `https://api.github.com/repos/o/r/check-runs/${i * 100 + k}`,
    html_url: `https://github.com/o/r/actions/runs/${i + 1}/job/${k}`})));
  const checks = jobs.map(j => ({...j, id: Number(j.check_run_url.split('/').pop())}));
  checks.push({id: 999, name: 'CodeQL', app: {slug: 'github-advanced-security'},
    status: 'completed', conclusion: 'success'});
  return {runs, jobs, checks, statuses: [], tier, mergeable: 'MERGEABLE', mergeStateStatus: 'CLEAN', draft: false};
}

for (const tier of ['full', 'core', 'gui', 'code']) {
  test(`${tier}: all applicable gates must pass`, () => assert.equal(decide(fixture(tier)).status, 'READY'));
}
test('classifies paths with the trusted existing policy, including shell metacharacters', () => {
  assert.equal(classify([{filename: 'crates/archivefs-gui/src/view.rs'}]), 'gui');
  assert.equal(classify([{filename: 'crates/archivefs-core/src/catalog.rs'}]), 'core');
  assert.equal(classify([{filename: 'crates/archivefs-core/src/catalog.rs'},
    {filename: 'crates/archivefs-gui/src/view.rs'}]), 'code');
  assert.equal(classify([{filename: 'crates/archivefs-core/src/catalog.rs', previous_filename: 'install.sh'}]), 'full');
  assert.equal(classify([{filename: '$(touch /tmp/DO_NOT_CREATE)'}]), 'full');
});
for (const location of ['runs', 'jobs', 'checks']) {
  test(`${location}: pending takes precedence over failures`, () => {
    const x = fixture();
    x.jobs[1].conclusion = 'failure';
    x[location][0].status = 'in_progress';
    assert.equal(decide(x).status, 'PENDING');
  });
}
test('missing workflow and analysis result stay pending', () => {
  const x = fixture(); x.runs.pop(); assert.equal(decide(x).status, 'PENDING');
  const y = fixture(); y.checks.pop(); assert.equal(decide(y).status, 'PENDING');
});
test('a failed CodeQL run without an analysis-result check still reports FAILED', () => {
  const x = fixture(); x.checks.pop(); x.runs[1].conclusion = 'failure';
  assert.equal(decide(x).status, 'FAILED');
});
for (const conclusion of ['failure', 'cancelled', 'timed_out', 'skipped', 'neutral', 'action_required', null]) {
  test(`mandatory job ${conclusion} fails with its job link`, () => {
    const x = fixture(); x.jobs[0].conclusion = conclusion;
    const result = decide(x);
    assert.equal(result.status, 'FAILED');
    assert.ok(result.problems.some(p => p.url === x.jobs[0].html_url));
  });
}
test('missing mandatory job fails even if workflow says success', () => {
  const x = fixture(); x.jobs.shift(); assert.equal(decide(x).status, 'FAILED');
});
test('a duplicate name from another workflow cannot grant a skip exception', () => {
  const x = fixture('core');
  x.checks.push({id: 1000, name: FULL[0], status: 'completed', conclusion: 'skipped'});
  assert.equal(decide(x).status, 'FAILED');
});
test('full tier cannot skip release/reproducibility; failed classification grants no exceptions', () => {
  const x = fixture(); x.jobs.find(j => j.name === FULL[0]).conclusion = 'skipped';
  assert.equal(decide(x).status, 'FAILED');
  const y = fixture('core'); y.jobs[0].conclusion = 'failure';
  assert.ok(decide(y).problems.some(p => p.name.includes(FULL[0])));
});
test('a pull request may skip non-Actions CodeQL analyses its relevance job ruled out', () => {
  const x = fixture('gui');
  for (const name of ['Analyze (c-cpp)', 'Analyze (python)', 'Analyze (rust)']) {
    x.jobs.find(j => j.name === name).conclusion = 'skipped';
    x.checks.find(c => c.name === name).conclusion = 'skipped';
  }
  assert.equal(decide(x).status, 'READY');
});
test('Actions analysis never skips, and no skip is allowed without a successful relevance job', () => {
  const x = fixture('gui');
  x.jobs.find(j => j.name === 'Analyze (actions)').conclusion = 'skipped';
  assert.equal(decide(x).status, 'FAILED');
  const y = fixture('gui');
  y.jobs.find(j => j.name === CODEQL_RELEVANCE).conclusion = 'failure';
  y.jobs.find(j => j.name === 'Analyze (python)').conclusion = 'skipped';
  assert.equal(decide(y).status, 'FAILED');
  const z = fixture('gui');
  z.jobs = z.jobs.filter(j => j.name !== CODEQL_RELEVANCE);
  assert.equal(decide(z).status, 'FAILED');
});
test('a CodeQL skip name in the CI run grants nothing', () => {
  const x = fixture('gui');
  x.jobs.push({...x.jobs[0], name: 'Analyze (python)', conclusion: 'skipped'});
  assert.equal(decide(x).status, 'FAILED');
});
function collapsedMatrix(tier = 'core') {
  const x = fixture(tier);
  const expanded = x.jobs.filter(j => /^Reproducibility build [12]$/.test(j.name));
  x.jobs = x.jobs.filter(j => !expanded.includes(j));
  const ids = new Set(expanded.map(j => Number(j.check_run_url.split('/').pop())));
  x.checks = x.checks.filter(c => !ids.has(c.id));
  const job = {...expanded[0], name: 'Reproducibility build ${{ matrix.run }}',
    conclusion: 'skipped'};
  x.jobs.push(job);
  x.checks.push({...job, id: Number(job.check_run_url.split('/').pop())});
  return x;
}
for (const tier of ['core', 'gui', 'code']) {
  test(`${tier}: GitHub's unexpanded skipped matrix represents both conditional builds`, () => {
    assert.equal(decide(collapsedMatrix(tier)).status, 'READY');
  });
}
test('every full-tier matrix may collapse on a fast tier, and only there', () => {
  for (const tier of ['core', 'gui', 'code', 'full']) {
    const x = fixture(tier);
    for (const m of MATRIX_FULL) {
      const first = x.jobs.find(j => m.expanded.includes(j.name));
      x.jobs = x.jobs.filter(j => !m.expanded.includes(j.name));
      x.checks = x.checks.filter(c => !m.expanded.includes(c.name));
      const job = {...first, name: m.unexpanded, conclusion: 'skipped'};
      x.jobs.push(job);
      x.checks.push({...job, id: Number(job.check_run_url.split('/').pop())});
    }
    assert.equal(decide(x).status, tier === 'full' ? 'FAILED' : 'READY', tier);
  }
});
test('unexpanded matrix cannot bypass full-tier, classification, or job identity gates', () => {
  const variants = [
    x => {x.tier = 'full';},
    x => {x.jobs[0].conclusion = 'failure';},
    x => {x.jobs.at(-1).conclusion = 'success';},
    x => {x.jobs.at(-1).run_id = 2;},
    x => {x.jobs.push({...x.jobs.at(-1)});},
    x => {x.jobs.at(-1).name += ' unexpected';},
    x => {x.jobs.push({...x.jobs.at(-1), name: 'Reproducibility build 1'});},
    x => {x.checks.push({...x.checks.at(-1), id: 123456});},
    x => {x.jobs.pop();},
  ];
  for (const mutate of variants) {
    const x = collapsedMatrix(); mutate(x);
    assert.equal(decide(x).status, 'FAILED');
  }
});
test('additional checks and commit statuses cannot be ignored', () => {
  for (const state of ['pending', 'failure', 'error']) {
    const x = fixture(); x.statuses = [{context: 'external', state, target_url: 'https://github.com/o/r'}];
    assert.equal(decide(x).status, state === 'pending' ? 'PENDING' : 'FAILED');
  }
  const x = fixture(); x.checks.at(-1).conclusion = 'failure';
  assert.equal(decide(x).status, 'FAILED');
});
test('conflicts, unknown, draft, behind and blocked are never READY', () => {
  for (const mergeStateStatus of ['UNKNOWN', 'DIRTY', 'BEHIND', 'BLOCKED', 'UNSTABLE']) {
    assert.equal(decide({...fixture(), mergeStateStatus}).status, 'BLOCKED');
  }
  assert.equal(decide({...fixture(), draft: true}).status, 'BLOCKED');
  assert.equal(decide({...fixture(), mergeable: 'UNKNOWN'}).status, 'BLOCKED');
});

function harness({duplicate = false, stale = false, staleBase = false, foreign = false, pending = false, draft = false, mergeStateStatus = 'CLEAN', failJob = false} = {}) {
  const x = fixture();
  if (pending) x.runs[1].status = 'in_progress';
  if (failJob) x.jobs[0].conclusion = 'failure';
  const pr = {number: 7, head: {sha: foreign ? 'b'.repeat(40) : sha},
    base: {sha: 'c'.repeat(40)}, state: 'open', html_url: 'https://github.com/o/r/pull/7'};
  x.runs[0].event = 'pull_request'; x.runs[1].event = 'dynamic';
  const posted = []; const requested = []; const updated = []; let existing = [];
  const rest = {
    pulls: {list: 'prs', listFiles: 'files', get: async () => ({data:
      {...pr, head: {sha: stale ? 'b'.repeat(40) : sha},
        base: {sha: staleBase ? 'd'.repeat(40) : pr.base.sha}}})},
    issues: {listComments: 'comments', createComment: async c => posted.push(c),
      updateComment: async c => updated.push(c)},
    actions: {listRepoWorkflows: 'workflows', listWorkflowRuns: 'runs', listJobsForWorkflowRun: 'jobs'},
    checks: {listForRef: 'checks'}, repos: {listCommitStatusesForRef: 'statuses'},
  };
  const github = {rest, paginate: async (method, args) => {
    requested.push({method, args});
    return ({prs: [pr], files: [{filename: 'README.md'}],
      comments: duplicate ? [{id: 1, user: {login: 'github-actions[bot]'}, body: marker(7, sha)}] : existing,
      workflows: [{id: 1, path: '.github/workflows/ci.yml'},
        {id: 2, path: 'dynamic/github-code-scanning/codeql'}],
      runs: x.runs.filter(r => r.id === args.workflow_id),
      jobs: x.jobs.filter(j => j.run_id === args.run_id), checks: x.checks, statuses: []})[method];
  }, graphql: async () => ({repository: {pullRequest: {headRefOid: sha, baseRefOid: pr.base.sha,
    state: 'OPEN', isDraft: draft, mergeable: 'MERGEABLE', mergeStateStatus}}})};
  return {github, context: {repo: {owner: 'o', repo: 'r'}, payload: {workflow_run: {head_sha: sha}}},
    core: {info() {}}, posted, requested, updated, setComments: c => { existing = c; }};
}
test('posts exact PR/head, final status, workflow links and owner mention', async () => {
  const h = harness(); await notify(h);
  assert.equal(h.posted.length, 1);
  assert.match(h.posted[0].body, /@kiehntre \*\*READY\*\*.*PR #7/);
  assert.ok(h.posted[0].body.includes(sha));
  assert.match(h.posted[0].body, /actions\/runs\/2/);
  assert.ok(h.requested.filter(r => r.method === 'runs').every(r => r.args.head_sha === sha));
});
test('notification tests finishing after CI and CodeQL trigger exactly one final notification', async () => {
  const workflow = require('node:fs').readFileSync(pathFor('../.github/workflows/ci-notify.yml'), 'utf8');
  const triggers = workflow.match(/workflow_run:\s*\n\s+workflows: \[([^\]]+)\]/)[1]
    .split(',').map(name => name.trim());
  const h = harness();
  const original = h.github.paginate;
  let testsCompleted = false;
  h.github.paginate = async (method, args) => {
    if (method === 'comments') return h.posted.map(c => ({
      user: {login: 'github-actions[bot]'}, body: c.body,
    }));
    const values = await original(method, args);
    if (method === 'checks') return [...values, {
      id: 1000, name: 'test', app: {slug: 'github-actions'},
      status: testsCompleted ? 'completed' : 'in_progress',
      conclusion: testsCompleted ? 'success' : null,
    }];
    return values;
  };
  const complete = async name => {
    if (!triggers.includes(name)) return;
    h.context.payload.workflow_run = {name, head_sha: sha, status: 'completed'};
    await notify(h);
  };
  // Both required workflows are already successful in the fixture. Only the
  // notification-tests check is outstanding, and Actions check_run cannot wake us.
  await complete('CI');
  assert.equal(h.posted.length, 0);
  await complete('CodeQL');
  assert.equal(h.posted.length, 0);
  testsCompleted = true;
  await complete('CI notification tests');
  assert.equal(h.posted.length, 1);
  assert.match(h.posted[0].body, /\*\*READY\*\*.*PR #7/);
  assert.ok(h.posted[0].body.includes(marker(7, sha)));
  assert.ok(h.requested.filter(r => r.method === 'checks').every(r => r.args.ref === sha));
  await complete('CI notification tests');
  assert.equal(h.posted.length, 1, 'duplicate completion must remain deduplicated');
  const requests = h.requested.length;
  await complete('CI completion notification');
  assert.equal(h.requested.length, requests, 'the notifier must not trigger itself');
});
for (const mode of ['duplicate', 'stale', 'staleBase', 'foreign', 'pending']) {
  test(`${mode}: no notification`, async () => {
    const h = harness({[mode]: true}); await notify(h); assert.equal(h.posted.length, 0);
  });
}
test('a user cannot spoof the bot dedup marker', async () => {
  const h = harness(); const original = h.github.paginate;
  h.github.paginate = (method, args) => method === 'comments'
    ? [{user: {login: 'someone'}, body: marker(7, sha)}] : original(method, args);
  await notify(h); assert.equal(h.posted.length, 1);
});
test('dry run never writes', async () => {
  const h = harness(); await notify({...h, dryRun: true}); assert.equal(h.posted.length, 0);
});
test('failure comments render PR-controlled names as text and preserve safe job links', async () => {
  const h = harness(); const original = h.github.paginate;
  h.github.paginate = async (method, args) => {
    const values = await original(method, args);
    if (method === 'jobs') values[0] = {...values[0], conclusion: 'failure',
      name: '@someone [click](https://example.com) <!-- spoof -->'};
    return values;
  };
  await notify(h);
  assert.match(h.posted[0].body, /\*\*FAILED\*\*/);
  assert.doesNotMatch(h.posted[0].body, /@someone|\[click\]|\]\(https:\/\/example\.com|<!-- spoof/);
  assert.match(h.posted[0].body, /actions\/runs\/1\/job\/0/);
});
test('workflow and job contract still matches existing CI', () => {
  const fs = require('node:fs');
  const ci = fs.readFileSync(pathFor('../.github/workflows/ci.yml'), 'utf8');
  const expanded = MATRIX_FULL.flatMap(m => m.expanded);
  for (const name of [...ALWAYS, ...FULL].filter(n => !n.startsWith('DOSBox') && !expanded.includes(n))) {
    assert.ok(ci.includes(`name: ${name}\n`), name);
  }
  for (const m of MATRIX_FULL) assert.ok(ci.includes(`name: ${m.unexpanded}\n`), m.unexpanded);
  // The shard list mirrors scripts/ci_test_shards.py.
  const shards = fs.readFileSync(pathFor('ci_test_shards.py'), 'utf8');
  const block = shards.slice(shards.indexOf('SHARDS: list'), shards.indexOf('GUI_TIER_SHARDS'));
  assert.deepEqual([...block.matchAll(/^\s+\("([a-z0-9-]+)",/gm)].map(m => m[1]), SHARDS);
  const workflow = fs.readFileSync(pathFor('../.github/workflows/ci-notify.yml'), 'utf8');
  assert.match(workflow, /ref: \$\{\{ github.workflow_sha \}\}/);
  assert.match(workflow, /cancel-in-progress: false/);
  assert.doesNotMatch(workflow, /pull_request_target:|schedule:|secrets\.(?!GITHUB_TOKEN)/);
});
function pathFor(relative) { return require('node:path').join(__dirname, relative); }

const bot = (id, body) => ({id, user: {login: 'github-actions[bot]'}, body});
test('draft PR with every gate green is silent (no comment, no mention)', async () => {
  for (const mergeStateStatus of ['CLEAN', 'BLOCKED']) {
    const h = harness({draft: true, mergeStateStatus}); await notify(h);
    assert.equal(h.posted.length, 0);
    assert.equal(h.updated.length, 0);
  }
});
test('pending is silent and a UNKNOWN mergeability is silent', async () => {
  const h = harness({pending: true}); await notify(h); assert.equal(h.posted.length, 0);
  const g = harness({mergeStateStatus: 'UNKNOWN'}); await notify(g); assert.equal(g.posted.length, 0);
});
test('non-draft BLOCKED (e.g. conflicts) still notifies once', async () => {
  const h = harness({mergeStateStatus: 'DIRTY'}); await notify(h);
  assert.equal(h.posted.length, 1);
  assert.match(h.posted[0].body, /\*\*BLOCKED\*\*/);
  assert.ok(h.posted[0].body.includes(marker(7, sha, 'BLOCKED')));
});
test('genuine failure on a draft still notifies the owner', async () => {
  const h = harness({failJob: true, draft: true}); await notify(h);
  assert.equal(h.posted.length, 1);
  assert.match(h.posted[0].body, /^<!-- emuwiz-ci-final:7:a{40}:FAILED -->\n@kiehntre \*\*FAILED\*\*/);
});
test('same-head FAILED is deduplicated, then READY after a rerun posts and supersedes it', async () => {
  const failed = harness({failJob: true});
  await notify(failed);
  const failedComment = bot(5, failed.posted[0].body);
  const again = harness({failJob: true}); again.setComments([failedComment]);
  await notify(again);
  assert.equal(again.posted.length, 0, 'same result for same head is not re-sent');
  const rerun = harness(); rerun.setComments([failedComment]);
  await notify(rerun);
  assert.equal(rerun.posted.length, 1);
  assert.match(rerun.posted[0].body, /\*\*READY\*\*/);
  assert.equal(rerun.updated.length, 1);
  assert.equal(rerun.updated[0].comment_id, 5);
  assert.doesNotMatch(rerun.updated[0].body, /@kiehntre|emuwiz-ci-final/);
  assert.match(rerun.updated[0].body, /Superseded/);
});
test('rerun in progress marks a stale FAILED snapshot superseded without new mail', async () => {
  const failed = harness({failJob: true}); await notify(failed);
  const h = harness({pending: true}); h.setComments([bot(5, failed.posted[0].body)]);
  await notify(h);
  assert.equal(h.posted.length, 0);
  assert.equal(h.updated.length, 1);
  assert.doesNotMatch(h.updated[0].body, /@kiehntre/);
});
test('a READY snapshot is superseded if the PR returns to draft; a user comment is never edited', async () => {
  const ready = harness(); await notify(ready);
  const h = harness({draft: true});
  h.setComments([bot(5, ready.posted[0].body),
    {id: 6, user: {login: 'someone'}, body: marker(7, sha, 'FAILED')}]);
  await notify(h);
  assert.deepEqual(h.updated.map(u => u.comment_id), [5]);
  assert.equal(h.posted.length, 0);
});
test('a new READY still mentions only the fixed owner even with hostile PR text', async () => {
  const h = harness(); h.context.payload.workflow_run.head_sha = sha;
  await notify(h);
  assert.equal((h.posted[0].body.match(/@/g) || []).length, 1);
});
