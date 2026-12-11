"""共有台帳の手順の総当たり（#342 試作）。1つの取消側と2つのHost。
Hostの各手順の間に他者の手順が割り込むすべての順序を調べる。
不変条件: 取消完了(done=G)より後に、世代<Gの許可で配送・Worker実行をしない。"""
import sys
from collections import deque
# Host: (pc, g, lease, worker) / 取消側: (pc, g)
#  idle -> 世代を読む(read) -> 借用(opened) -> 読み直し(held) -> 確認して配送(checked)
def steps(s, mut):
    cur, done, rev, hosts = s
    out = []
    rpc, rg = rev
    if rpc == 'idle' and cur < 3: out.append(('revoke', (cur+1, done, ('wait', cur+1), hosts), None))
    if rpc == 'wait' and (mut == 'nowait' or not any(h[2] and h[2] < rg for h in hosts)):
        out.append(('complete', (cur, max(done, rg), ('idle', 0), hosts), None))
    if rpc == 'wait': out.append(('revoker-crash', (cur, done, ('idle', 0), hosts), None))
    for i, (pc, g, lease, w) in enumerate(hosts):
        def put(name, h, ev=None):
            out.append((f'h{i}:{name}', (cur, done, rev, hosts[:i]+(h,)+hosts[i+1:]), ev))
        keep = (lambda x: 0 if mut == 'nolease' else x)
        if pc == 'idle': put('read', ('read', cur, 0, 0))
        if pc == 'read': put('open', ('opened', g, keep(g), 0))
        if pc == 'opened':
            if mut == 'noreread' or cur == g: put('held', ('held', g, lease, 0))
            else: put('retry', ('idle', 0, 0, 0))
        if pc == 'held':
            # 配送前の確認。確認と実行は別の手順（割り込み可能）。
            if cur == g or mut in ('nocheck',): put('check', ('checked', g, lease, w))
            else:
                if mut == 'earlydrop' and w: put('drop-first', ('stopping', g, 0, w))
                else: put('stop', ('stopping', g, lease, w))
                # 影響のない取消: 新しい世代を先に借りてから古い世代を手放す
                put('swap-read', ('swap', cur, lease, w, ) )
        if pc == 'checked': put('dispatch', ('held', g, lease, 1), g)
        if pc == 'held' and w: put('worker-acts', (pc, g, lease, w), g)
        if pc == 'stopping':
            if w: put('worker-acts', (pc, g, lease, w), g); put('worker-ends', (pc, g, lease, 0))
            else: put('release', ('idle', 0, 0, 0))
        if pc == 'swap':
            # 新世代の借用中は両方を持つ。旧世代(lease)で最小側を代表させる
            if cur == g: put('swap-done', ('held', g, keep(g), w))
            else: put('swap-again', ('swap', cur, lease, w))
            if w: put('worker-acts', (pc, g, lease, w), lease if lease else g)
        put('crash', ('idle', 0, 0, 0))
    return out
def run(mut):
    start = (1, 0, ('idle', 0), (('idle', 0, 0, 0),)*2)
    seen = {start}; q = deque([(start, ())]); parents = {start: None}
    q = deque([start]); bad = None; transitions = 0
    while q:
        s = q.popleft()
        for name, n, ev in steps(s, mut):
            transitions += 1
            if ev is not None and ev < s[1] and bad is None:
                path = [name]; c = s
                while parents[c]: path.append(parents[c][1]); c = parents[c][0]
                bad = path[::-1]
            if n not in seen: seen.add(n); parents[n] = (s, name); q.append(n)
    return len(seen), transitions, bad
ok = True
for mut in ('', 'nolease', 'earlydrop', 'nowait', 'noreread', 'nocheck'):
    states, tr, bad = run(mut)
    print(f"{mut or '正しい手順'}: 状態{states} 遷移{tr} 違反={'あり ' + ' > '.join(bad) if bad else 'なし'}")
    if mut == '' and bad: ok = False
    if mut in ('nolease', 'earlydrop', 'nowait') and not bad: ok = False
sys.exit(0 if ok else 1)
