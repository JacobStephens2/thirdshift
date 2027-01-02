#!/usr/bin/env python3
"""Final exam for job 1: today's thirdshift against the new version, on finished November-December tickets.

  exam.py setup        make this folder ready; prints the Claude account and stops if something is missing
  exam.py setup-screen the same without Claude, for the machine that only screens
  exam.py screen N     no Claude use: find N tickets whose tests fail before the real fix and pass after it (restartable)
  exam.py score        uses Claude: judge tests, run both versions on at most 10 tickets, grade; then stop (restartable)
  exam.py report       print the table, the tokens and the account

Everything is written inside this script's folder (plus Claude's own session files under ~/.claude/projects).
Nothing here pushes, merges, or writes to GitHub: the copies have no remote and git and gh get no login.
To stop: touch STOP in this folder; no new attempt starts after that. A plan limit ends every running session at once."""
import collections, concurrent.futures as cf, datetime, json, os, re, shutil, signal, subprocess, sys, threading, time, urllib.request

ROOT = os.path.dirname(os.path.abspath(__file__))
REPO = 'JacobStephens2/thirdshift'
MAX_TICKETS = 10                 # the user's limit: ten, then stop
AT_ONCE = 4                      # attempts side by side
FREE_GB, FREE_DISK_GB = 10, 15   # wait below this much free memory (no swap here) or disk
LAST_START = datetime.datetime(2027, 1, 3, 20, 0)  # nothing new starts after Sunday evening
OPUS, SONNET = os.environ.get('EXAM_LARGE_MODEL', ''), os.environ.get('EXAM_SMALL_MODEL', '')  # the exact model names the run uses; see README.md
PRICE = {OPUS: (4, 5, .2, 20), SONNET: (2, 2.5, .1, 10)}  # $ per million: fresh input, cache write, cache read, output
TODAY = '7eff57ba1e68adb54ad3a5a0f4b1e75f93d7784b'        # thirdshift 0.51.8, where today's skills are read from
p = lambda *a: os.path.join(ROOT, *a)
MAIN = p('main')                 # a fresh clone in this folder, never one of the existing ones
grade_lock, quota = threading.Lock(), threading.Event()
load = lambda f, d=None: json.load(open(f)) if os.path.exists(f) else d
def say(*a): print(datetime.datetime.now().strftime('%d %b %H:%M:%S'), *a, flush=True)
def save(f, x):
    os.makedirs(os.path.dirname(f), exist_ok=True)
    with open(f + '.tmp', 'w') as h: json.dump(x, h, indent=1)
    os.replace(f + '.tmp', f)

def run(a, cwd=None, env=None, t=900):
    """Run a command in its own process group, so a timeout ends all of it."""
    q = subprocess.Popen(a, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, text=True, errors='replace', start_new_session=True)
    try: o = q.communicate(timeout=t)[0]; return q.returncode, o
    except subprocess.TimeoutExpired:
        os.killpg(q.pid, signal.SIGKILL); return 124, q.communicate()[0]
def must(a, **k):
    rc, o = run(a, **k)
    if rc: raise RuntimeError(f"{' '.join(a)[:200]}: {o[-800:]}")
    return o
def git(d, *a): return must(['git', *a], cwd=d, env=quiet_env()).strip()

def quiet_env():
    """The user's environment without any GitHub login or API key, and with git told to ask nobody. Claude uses the plan login it already has."""
    e = {k: v for k, v in os.environ.items() if not re.match(r'(GH_|GITHUB_|GIT_|ANTHROPIC_|CLAUDE(?!_CONFIG_DIR)|THIRDSHIFT)', k)}
    e.update(GIT_CONFIG_GLOBAL=p('gitconfig'), GIT_TERMINAL_PROMPT='0', GIT_SSH_COMMAND='false', GH_CONFIG_DIR=p('no-gh-login'), CLAUDE_CODE_DISABLE_AUTO_MEMORY='1')
    return e
def cargo_env(target):
    """Tests get their own home, so they cannot reach the real ~/.thirdshift, ~/.gitconfig or ~/.cargo."""
    e = {k: v for k, v in os.environ.items() if k in ('PATH', 'LANG', 'SSL_CERT_FILE')}
    e.update(HOME=p('testhome'), CARGO_HOME=p('cargo'), RUSTUP_HOME=p('rustup'), CARGO_TARGET_DIR=target,
             CARGO_BUILD_JOBS='4', CARGO_PROFILE_DEV_DEBUG='0', CARGO_PROFILE_TEST_DEBUG='0', CARGO_NET_OFFLINE='true', CARGO_TERM_COLOR='never', LC_ALL='C.UTF-8')
    return e
def wrapper(folder, target):
    """A `cargo` for the agents that always builds in their own folder with the test home."""
    os.makedirs(folder, exist_ok=True); e = cargo_env(target); path = e.pop('PATH')
    with open(f'{folder}/cargo', 'w') as h:
        h.write('#!/bin/sh\nunset GIT_CONFIG_GLOBAL GIT_TERMINAL_PROMPT GIT_SSH_COMMAND GH_CONFIG_DIR\n' + ''.join(f"export {k}='{v}'\n" for k, v in e.items()) + f"exec '{shutil.which('cargo', path=path)}' \"$@\"\n")
    os.chmod(f'{folder}/cargo', 0o755)

def room():
    """Wait for memory and disk; the scheduled thirdshift runs come first."""
    while True:
        m = int(re.search(r'MemAvailable:\s+(\d+)', open('/proc/meminfo').read())[1]) / 1e6
        if m >= FREE_GB and shutil.disk_usage(ROOT).free / 1e9 >= FREE_DISK_GB: return
        time.sleep(20)
def stopped(): return quota.is_set() or os.path.exists(p('STOP')) or datetime.datetime.now() > LAST_START

# ---------- tests ----------
def parse(o):
    d, cur = {}, None
    for l in o.splitlines():
        m = re.match(r'test (\S+)(?: - should panic)? \.\.\. (.*)$', l); x = m[2].strip() if m else l.strip()
        if m: cur = m[1]; d[cur] = 'fail'
        if cur and re.match(r'(ok|FAILED|ignored)\b', x) and (m or x in ('ok', 'FAILED')):
            d[cur] = 'ok' if x.startswith('ok') else 'ignored' if x.startswith('ignored') else 'fail'; cur = None
        elif cur and l.startswith('test result:'): cur = None
    tail = o[o.find('\nfailures:'):] if '\nfailures:' in o else ''
    for m in re.finditer(r'^    (\S+)$', tail, re.M): d[m[1]] = 'fail'
    return d
def tests(wt, targets, target_dir, only=(), threads=6, t=1500):
    if sum(os.lstat(os.path.join(x, f)).st_size for x, _, fs in os.walk(target_dir) for f in fs) > 8e9: shutil.rmtree(target_dir)  # old builds pile up
    room(); a = ['nice', '-n', '10', 'cargo', 'test', '--no-fail-fast'] + [y for x in targets for y in ('--test', x)]
    o = run(a + ['--', f'--test-threads={threads}', *(['--exact', *only] if only else [])], cwd=wt, env=cargo_env(target_dir), t=t)[1]
    return o, parse(o)
def worktree(name, commit, src=None):
    wt = p('work', name)
    if not os.path.exists(wt): must(['git', 'clone', '-q', '--no-checkout', MAIN, wt], env=quiet_env())
    if src: git(wt, 'fetch', '-q', src, commit)
    git(wt, 'checkout', '-q', '-f', '--detach', commit); git(wt, 'clean', '-fdq'); return wt
def targets(v, wt): return [t for t in v['targets'] if os.path.exists(f'{wt}/tests/{t}.rs')]
def screen_one(v):
    """The ticket's own tests at its starting commit and at the real fix."""
    f = p('screen', v['id'] + '.json')
    if os.path.exists(f): return load(f)
    wt = worktree('screen', v['base']); git(wt, 'checkout', '-q', v['fix'], '--', 'tests'); tg = targets(v, wt)
    b = tests(wt, tg, p('work', 'screen-target'))[1]
    wt = worktree('screen', v['fix']); h = tests(wt, tg, p('work', 'screen-target'))[1]
    good = [k for k in h if h[k] == 'ok']; r = dict(id=v['id'], targets=tg, f2p=sorted(k for k in good if b.get(k) != 'ok'), p2p=sorted(k for k in good if b.get(k) == 'ok'), machine=os.uname().machine)
    r['usable'] = 1 <= len(r['f2p']) and len(good) >= len(h) / 2; save(f, r); say('screened', v['id'], 'usable' if r['usable'] else 'not usable', len(r['f2p']), len(r['p2p'])); return r
def screen(n):
    done = 0
    for v in load(p('tickets.json')):
        if done >= n or stopped(): break
        done += bool(screen_one(v)['usable'])
    say('usable tickets:', done)

# ---------- Claude ----------
NOT_ALLOWED = ['WebFetch', 'WebSearch', 'Agent', 'Task', 'Workflow', 'SendMessage', 'ListAgents', 'PushNotification', 'RemoteTrigger', 'CronCreate', 'CronDelete', 'ScheduleWakeup', 'SavePlugin', 'EnterWorktree',
               'Bash(gh:*)', 'Bash(curl:*)', 'Bash(wget:*)', 'Bash(ssh:*)', 'Bash(git push:*)', 'Bash(git fetch:*)', 'Bash(git clone http:*)', 'Bash(crontab:*)', 'Bash(systemctl:*)']
def claude(prompt, cwd, log, model, resume=None, t=7200):
    """One headless Claude turn with this machine's existing login. Returns (final text, session id); the full record goes to `log`."""
    room()
    if quota.is_set(): raise RuntimeError('plan limit')
    a = ['nice', '-n', '10', 'claude', '-p', '--model', model, '--effort', 'high', '--permission-mode', 'auto', '--setting-sources', 'project', '--strict-mcp-config', '--mcp-config', '{"mcpServers":{}}',
         '--output-format', 'stream-json', '--verbose', '--disallowedTools', ','.join(NOT_ALLOWED)] + (['--resume', resume] if resume else []) + ['--add-dir', os.path.dirname(cwd), p('today-skills')]
    os.makedirs(os.path.dirname(log), exist_ok=True)
    with open(log, 'w') as h, open(log + '.err', 'w') as err:
        q = subprocess.Popen(a, cwd=cwd, env=quiet_env(), stdin=subprocess.PIPE, stdout=h, stderr=err, text=True, start_new_session=True)
        try: q.stdin.write(prompt); q.stdin.close()
        except BrokenPipeError: pass
        begun = time.time()
        while q.poll() is None:
            time.sleep(2)
            if over_limit(log): quota.set()
            if quota.is_set() or time.time() - begun > t: os.killpg(q.pid, signal.SIGKILL); q.wait()
    end = [d for d in records(log) if d.get('type') == 'result']; text = str((end[-1].get('result') if end else '') or ''); bad = not end or end[-1].get('is_error')
    if over_limit(log) or bad and (quota.is_set() or re.search(r'(?i)(usage|session|weekly|rate|plan|5-hour) limit|limit reached|hit your|quota|out of (extra )?usage|\b429\b', text + open(log + '.err').read())):
        quota.set(); open(p('STOP'), 'w').write(f'plan limit: {text[:300]}\n'); say('PLAN LIMIT, stopping:', text[:300]); raise RuntimeError('plan limit')
    if bad: raise RuntimeError(f'claude ended badly: {text[:200]} {open(log + ".err").read()[-300:]}')
    return text, end[-1]['session_id']
def over_limit(log):
    """True once the plan refuses more, or once Claude Code starts using paid extra usage instead of the plan."""
    return any(i.get('status') == 'rejected' or i.get('isUsingOverage') for d in records(log) if d.get('type') == 'rate_limit_event' for i in [d.get('rate_limit_info') or {}])
def records(f):
    for l in open(f, errors='replace') if os.path.exists(f) else []:
        try: yield json.loads(l)
        except ValueError: pass
def use(logs):
    """Tokens and list-price dollars. `billed` is Claude Code's own figure; `fair` leaves out cache that expired while the machine was busy (the rule used on the learning tickets)."""
    r = collections.Counter(); prev = {}
    price = lambda m: next((v for k, v in PRICE.items() if m.startswith(k)), PRICE[OPUS])
    for f in logs:
        msgs = {}; sid = None; end = {}
        for d in records(f):
            sid = sid or d.get('session_id'); m = d.get('message') or {}
            if d.get('type') == 'assistant' and m.get('usage'): msgs[m['id']] = (m['model'], m['usage'])
            if d.get('type') == 'result': end = d
        for model, u in msgs.values():
            q = price(model); size = u['input_tokens'] + u.get('cache_creation_input_tokens', 0) + u.get('cache_read_input_tokens', 0)
            old = min(prev[sid], size) if sid in prev else u.get('cache_read_input_tokens', 0); prev[sid] = size
            r['input'] += size; r['fair'] += (q[2] * old + q[1] * (size - old)) / 1e6
        out = {m: u['outputTokens'] for m, u in (end.get('modelUsage') or {}).items()} or collections.Counter()
        if not out:  # an interrupted turn has no totals
            for model, u in msgs.values(): out[model] += u['output_tokens']
        for model, n in out.items(): r['output'] += n; r['fair'] += price(model)[3] * n / 1e6
        r['billed'] += end.get('total_cost_usd') or 0
    return {k: round(v, 4) for k, v in r.items()}
def flags(logs, own):
    """Anything an agent did outside its own folder or towards the network, for a person to look at."""
    out = []
    for f in logs:
        for d in records(f):
            for c in (d.get('message') or {}).get('content') or [] if d.get('type') == 'assistant' else []:
                if c.get('type') != 'tool_use': continue
                i = json.dumps(c['input'])
                for x in re.findall(r'(?:/home/|/Users/|~/|\$HOME/)[^\s"\'\\;|&)]*', i):
                    if not x.startswith((own, p('today-skills'), p('cargo'), p('rustup'))) and x.rstrip('/') != own.rstrip('/'): out.append(x[:160])
                if c['name'] == 'Bash' and re.search(r'(^|[;&|(\n]\s*)(gh|curl|wget|ssh|ps|pgrep|top) ', c['input'].get('command', '')): out.append(c['input']['command'][:160])
    return sorted(set(out))

# ---------- the ticket ----------
def ticket(v):
    """The issue as it stood when work on it began: trusted comments made before the fix's first commit. Public GitHub pages, no login."""
    f = p('tasks', v['id'] + '.md')
    if not os.path.exists(f):
        get = lambda u: json.load(urllib.request.urlopen(urllib.request.Request(f'https://api.github.com/repos/{REPO}/{u}', headers={'User-Agent': 'exam-script'}), timeout=60))
        first = min(int(x) for x in git(MAIN, 'log', '--format=%at', f"{v['base']}..{v['fix']}").split()); i = get(f"issues/{v['issue']}")
        when = lambda c: datetime.datetime.fromisoformat(c['created_at'].replace('Z', '+00:00')).timestamp()
        cs = [c for c in get(f"issues/{v['issue']}/comments?per_page=100") if c['author_association'] in ('OWNER', 'MEMBER', 'COLLABORATOR') and when(c) < first]
        os.makedirs(p('tasks'), exist_ok=True); open(f, 'w').write(f"# {i['title']}\n\n{i['body'] or ''}\n" + ''.join(f"\n## Comment\n\n{c['body']}\n" for c in cs))
    return f
def judge(v, s):
    """Before any attempt: which of the real tests ask for something the ticket never says? Those are dropped for both versions."""
    f = p('judged', v['id'] + '.json')
    if not os.path.exists(f):
        d = p('judge', v['id']); shutil.rmtree(d, ignore_errors=True); os.makedirs(d); r = git(MAIN, 'diff', v['base'], v['fix'], '--', 'tests'); open(f'{d}/tests.diff', 'w').write(r)
        open(f'{d}/src.diff', 'w').write(git(MAIN, 'diff', v['base'], v['fix'], '--', 'src')); shutil.copy(ticket(v), f'{d}/ticket.md'); copy(v, f'{d}/repo', issue=False)
        text = claude(open(p('prompts', 'judge.md')).read().replace('{DIR}', d).replace('{TESTS}', '\n'.join(s['f2p'])), f'{d}/repo', p('logs', v['id'], 'judge.jsonl'), OPUS)[0]
        save(f, json.loads(text[text.index('{'):text.rindex('}') + 1])); shutil.rmtree(d, ignore_errors=True)
    return load(f)
def confirm(v, s, j):
    """On this machine: the real fix must pass every test that will be used for grading."""
    f = p('confirmed', v['id'] + '.json')
    if not os.path.exists(f):
        with grade_lock: wt = worktree('grade', v['fix']); h = tests(wt, s['targets'], p('work', 'grade-target'))[1]
        no = {x['name'].split('::')[-1] for x in j['tests'] if not x['fair']}; ok = lambda t: h.get(t) == 'ok' and t.split('::')[-1] not in no
        r = dict(targets=s['targets'], f2p=[t for t in s['f2p'] if ok(t)], p2p=[t for t in s['p2p'] if ok(t)]); r['keep'] = bool(j['keep'] and r['f2p']); save(f, r)
    return load(f)

# ---------- one attempt ----------
def copy(v, d, issue=True):
    """History up to the starting commit only: no remote, no real fix, no ticket or pull request number in the path."""
    os.makedirs(d); git(d, 'init', '-q', '-b', 'main'); git(d, 'fetch', '-q', '--no-tags', MAIN, v['base']); git(d, 'reset', '-q', '--hard', 'FETCH_HEAD'); os.remove(f'{d}/.git/FETCH_HEAD')
    if run(['git', 'cat-file', '-e', v['fix']], cwd=d)[0] == 0: raise RuntimeError('the real fix is reachable')
    git(d, 'checkout', '-q', '-b', 'ticket')
    if issue: shutil.copy(ticket(v), f'{d}/.thirdshift-issue.md'); open(f'{d}/.git/info/exclude', 'a').write('\n.thirdshift-issue.md\n')
def grade(v, c, d, name):
    """Put the real tests over the attempt's last commit. Right = every fair test passes; a failed test gets one quiet rerun alone."""
    head = git(d, 'rev-parse', 'HEAD')
    with grade_lock:
        wt = worktree('grade', head, d); git(wt, 'checkout', '-q', v['fix'], '--', 'tests'); o, g = tests(wt, c['targets'], p('work', 'grade-target'))
        need = c['f2p'] + c['p2p']; again = [t for t in need if g.get(t) != 'ok']; rerun = []
        if again and g and len(again) <= 25:
            o2, g2 = tests(wt, c['targets'], p('work', 'grade-target'), only=again, threads=1); o += '\n===== RERUN =====\n' + o2
            rerun = [t for t in again if g2.get(t) == 'ok']; g.update({t: 'ok' for t in rerun})
    os.makedirs(p('logs', 'grades'), exist_ok=True); open(p('logs', 'grades', name + '.log'), 'w').write(o)
    bad = [t for t in need if g.get(t) != 'ok']; return dict(right=not bad and head != v['base'], failed=bad, checked=len(need), rerun=rerun, commit=head)
def attempt(v, c, version):
    name = f"{v['id']}-{version}"; f = p('results', name + '.json')
    if os.path.exists(f) or stopped(): return
    box = p('attempts', name); d = f'{box}/repo'; L = lambda s: p('logs', v['id'], f'{version}-{s}.jsonl')
    if os.path.exists(box):  # cut off earlier: start this attempt again, keeping the old record so its tokens still count
        shutil.rmtree(box)
        for s in ('build', 'review', 'standards', 'spec', 'fix'):
            if os.path.exists(L(s)): os.replace(L(s), L(s) + f'.dropped-{int(time.time())}')
    copy(v, d); os.makedirs(f'{box}/tmp'); wrapper(f'{box}/bin', f'{box}/target'); wrapper(f'{box}/review-bin', f'{box}/tmp/review-target'); say('start', name)
    text = lambda n, b='bin': (open(p('prompts', n + '.md')).read() + '\n' + open(p('prompts', 'rules.md')).read()).replace('{REPO}', d).replace('{SKILLS}', p('today-skills')).replace('{BIN}', f'{box}/{b}')
    msg, sid = claude(text(version + '-build'), d, L('build'), OPUS if version == 'today' else SONNET); first = grade(v, c, d, name + '-build')
    who = ('standards', 'spec') if version == 'today' else ('review',)
    with cf.ThreadPoolExecutor(2) as ex: reps = list(ex.map(lambda w: claude(text(f'{version}-{w}', 'bin' if version == 'today' else 'review-bin'), d, L(w), OPUS)[0], who))
    for w, r in zip(who, reps): open(f'{box}/report-{w}.md', 'w').write(r)
    msg, _ = claude(open(p('prompts', version + '-fix.md')).read().replace('{BOX}', box), d, L('fix'), OPUS if version == 'today' else SONNET, resume=sid)
    last = grade(v, c, d, name); logs = [L('build'), *map(L, who), L('fix')]
    save(f, dict(ticket=v['id'], version=version, before_review=first, final=last, use=use(logs), look_at=flags(logs, box), last_words=msg[-600:]))
    os.makedirs(p('kept'), exist_ok=True); run(['git', 'bundle', 'create', p('kept', name + '.bundle'), 'ticket', '^main'], cwd=d)
    for w in who: shutil.copy(f'{box}/report-{w}.md', p('kept', f'{name}-{w}.md'))
    shutil.rmtree(box); say('done', name, 'right' if last['right'] else 'WRONG', use(logs))
def safe(fn, *a):
    try: return fn(*a)
    except Exception as x: say('failed:', a[-1] if isinstance(a[-1], str) else '', type(x).__name__, str(x)[:300])

def score():
    """Pick the first ten tickets that are usable, fairly testable and right with the real fix; run both versions on each; stop."""
    chosen = []; fixed = load(p('chosen.json'), [])  # once ten are picked, they stay the ten
    todo = [(v, s) for v in load(p('tickets.json')) for s in [load(p('screen', v['id'] + '.json'))] if s and s['usable'] and (len(fixed) < MAX_TICKETS or v['id'] in fixed)]
    while todo and len(chosen) < MAX_TICKETS and not stopped():
        batch, todo = todo[:AT_ONCE], todo[AT_ONCE:]
        with cf.ThreadPoolExecutor(AT_ONCE) as ex: judged = list(ex.map(lambda x: safe(judge, *x) or safe(judge, *x), batch))
        for (v, s), j in zip(batch, judged):
            c = safe(confirm, v, s, j) if j and j['keep'] and len(chosen) < MAX_TICKETS else None
            if c and c['keep']: chosen.append((v, c)); say('in the exam:', v['id'], len(c['f2p']), 'new and', len(c['p2p']), 'old tests')
    if len(chosen) > len(fixed): save(p('chosen.json'), [v['id'] for v, _ in chosen])
    if len(chosen) < MAX_TICKETS: say('only', len(chosen), 'tickets are ready; screen more and run score again to reach', MAX_TICKETS)
    with cf.ThreadPoolExecutor(AT_ONCE) as ex: list(ex.map(lambda x: safe(attempt, *x), [(v, c, ver) for v, c in chosen for ver in ('today', 'new')]))
    report()

# ---------- set-up and report ----------
def account():
    rc, o = run(['claude', 'auth', 'status'], env=quiet_env(), t=60); return o.strip()
def setup(with_claude=True):
    """Rust itself is downloaded into this folder too, so the machine's own Rust stays as it is."""
    for x in ('git', 'cargo', 'rustup', 'cc') + (('claude', 'rg') if with_claude else ()):
        if not shutil.which(x): sys.exit(f'{x} is missing on this machine, nothing was started')
    for d in ('testhome', 'no-gh-login', 'work', 'logs', 'results'): os.makedirs(p(d), exist_ok=True)
    who = '[user]\n\tname = exam\n\temail = exam@example.com\n[init]\n\tdefaultBranch = main\n'; open(p('gitconfig'), 'w').write(who); open(p('testhome', '.gitconfig'), 'w').write(who)
    if not os.path.exists(MAIN): must(['git', 'clone', '-q', f'https://github.com/{REPO}.git', MAIN], env=quiet_env(), t=1800); git(MAIN, 'remote', 'remove', 'origin')
    if not os.path.exists(p('today-skills')): git(MAIN, 'worktree', 'add', '-q', '--detach', p('work', 'today'), TODAY); shutil.copytree(p('work', 'today', 'skills'), p('today-skills'))
    pin = re.search(r'channel = "([^"]+)"', open(p('work', 'today', 'rust-toolchain.toml')).read())[1]; must(['rustup', 'toolchain', 'install', pin, '--profile', 'minimal', '-c', 'rustfmt', '-c', 'clippy', '--no-self-update'], env=cargo_env(p('work', 'grade-target')), t=1800)
    miss = [v['id'] for v in load(p('tickets.json')) for c in (v['base'], v['fix']) if run(['git', 'cat-file', '-e', c], cwd=MAIN)[0]]; e = {**cargo_env(p('work', 'grade-target')), 'CARGO_NET_OFFLINE': 'false'}
    for v in load(p('tickets.json')): must(['cargo', 'fetch', '-q', '--locked'], cwd=worktree('grade', v['fix']), env=e, t=1800)
    say('commits missing:', miss or 'none'); say(run(['cargo', '--version'], cwd=p('work', 'grade'), env=e)[1].strip(), '| git', run(['git', '--version'])[1].strip())
    if with_claude: say('claude', run(['claude', '--version'])[1].strip(), '- account that would be billed:\n' + account())
def report():
    R = [load(p('results', f)) for f in sorted(os.listdir(p('results'))) if f.endswith('.json')]; print('\nticket  version  right  before review  $ list price  input tokens  output')
    for r in R: print(r['ticket'], r['version'].rjust(8), str(r['final']['right']).rjust(6), str(r['before_review']['right']).rjust(14), f"{r['use']['fair']:.2f}".rjust(13), f"{r['use']['input']:,.0f}".rjust(13), f"{r['use']['output']:,.0f}".rjust(7), '  look at: ' + '; '.join(r['look_at'][:3]) if r['look_at'] else '')
    for ver in ('today', 'new'): x = [r for r in R if r['version'] == ver]; print(ver, sum(r['final']['right'] for r in x), 'right of', len(x), f"${sum(r['use']['fair'] for r in x):.2f}")
    logs = [os.path.join(a, f) for a, _, fs in os.walk(p('logs')) for f in sorted(fs) if '.jsonl' in f and not f.endswith('.err')]; print('all Claude use, judges and dropped runs included:', json.dumps(use(logs))); print('billed to:\n' + account())
    if os.path.exists(p('STOP')): print('STOPPED:', open(p('STOP')).read())
if __name__ == '__main__':
    if os.path.exists('/proc/self/oom_score_adj'): open('/proc/self/oom_score_adj', 'w').write('800')  # if memory ever runs out, Linux ends this exam, not the scheduled runs
    cmd = sys.argv[1] if len(sys.argv) > 1 else ''
    if cmd in ('score', 'report') and not (OPUS and SONNET): sys.exit('set EXAM_LARGE_MODEL and EXAM_SMALL_MODEL first; nothing was started')
    {'setup': setup, 'setup-screen': lambda: setup(False), 'screen': lambda: screen(int(sys.argv[2])), 'score': score, 'report': report}.get(cmd, lambda: print(__doc__))()
