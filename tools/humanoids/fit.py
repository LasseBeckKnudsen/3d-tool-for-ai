"""Fit a kiln `skin` limb set (one limb per engine humanoid bone) to an extracted humanoid sample."""
import sys, json, numpy as np
from collections import Counter

def first(J, *names):
    for n in names:
        if n in J: return np.array(J[n], float)
    return None

def hexcol(cols):
    if len(cols) == 0: return '#b0b0b0'
    s = np.where(cols <= 0.0031308, cols*12.92, 1.055*np.power(np.clip(cols,0,1), 1/2.4)-0.055)
    q = [tuple((c*15).round().astype(int)) for c in s]
    top = Counter(q).most_common(1)[0][0]
    sel = s[[tuple(x)==top for x in q]].mean(0)
    return '#%02x%02x%02x' % tuple(int(round(255*min(1,max(0,v)))) for v in sel)

def section(P, a, b, t, half=0.28):
    d = b - a; L = np.linalg.norm(d); u = d / L
    rel = (P - a) @ u / L
    sel = P[np.abs(rel - t) <= half]
    if len(sel) < 6: sel = P[np.argsort(np.abs(rel - t))[:12]]
    front = np.array([0, -1.0, 0])
    if abs(u @ front) > 0.8: front = np.array([0, 0, 1.0])
    dep = front - (front @ u) * u; dep /= np.linalg.norm(dep)
    wid = np.cross(u, dep)
    c = a + t * d
    off = sel - c
    ow, od = off @ wid, off @ dep
    lo_w, hi_w = np.percentile(ow, [4, 96]); lo_d, hi_d = np.percentile(od, [4, 96])
    r = max((hi_w - lo_w) / 2, 1e-3); dr = max((hi_d - lo_d) / 2, 1e-3)
    centre = c + wid * (lo_w + hi_w) / 2 + dep * (lo_d + hi_d) / 2
    return centre, r, dr / r

def chain(P, a, b, n=3, half=0.28, keep_ends=False):
    pts, rad, dep = [], [], []
    for i in range(n):
        t = i / (n - 1)
        c, r, d = section(P, a, b, t, half)
        if keep_ends and i in (0, n-1): c = a + t*(b-a) + (c - (a + t*(b-a))) * 0.0
        pts.append(c); rad.append(r); dep.append(d)
    return pts, rad, dep

def far(P, origin, direction, q=97):
    u = direction / np.linalg.norm(direction)
    return origin + u * np.percentile((P - origin) @ u, q)

def fit(sample):
    d = json.load(open(sample))
    P = np.array(d['positions']); parts = np.array(d['parts']); C = np.array(d['colors']); J = d['joints']
    P[:, 2] -= P[:, 2].min(); H = P[:, 2].max()
    P /= H; J = {k: (np.array(v) - [0, 0, 0]) for k, v in J.items()}
    zmin = np.array(d['positions'])[:, 2].min()
    J = {k: (v - [0, 0, zmin]) / H for k, v in J.items()}
    cx = np.median(P[:, 0]); P[:, 0] -= cx
    for k in J: J[k][0] -= cx
    def V(*ps):
        m = np.isin(parts, ps); return P[m], C[m]
    # mirror the right side onto the left so the template is symmetric and uses every vertex
    def side(p): return p.replace('_r', '_l')
    Pm = P.copy(); Pm[:, 0] *= -1
    allP = np.r_[P, Pm]; allparts = np.r_[parts, [side(p) if p.endswith('_r') else p for p in parts]]
    allC = np.r_[C, C]
    left = (allP[:, 0] >= -0.02) | ~np.char.endswith(allparts.astype(str), '_l')
    pairs = [(k, k[:-2] + '.R') for k in J if k.endswith('.L') and k[:-2] + '.R' in J]
    sym = all(np.linalg.norm(J[a] * [-1, 1, 1] - J[b]) < 0.03 for a, b in pairs) if pairs else True
    n0 = len(P)
    def S(*ps):
        m = np.isin(allparts, ps) & ((allP[:, 0] > 0) | ~np.char.endswith(allparts.astype(str), '_l'))
        if not sym: m[n0:] = False
        return allP[m], allC[m]
    ex = {}
    head_P, head_C = S('head')
    arm_P, _ = S('upperarm_l', 'lowerarm_l', 'hand_l', 'arm_l')
    leg_P, _ = S('upperleg_l', 'lowerleg_l', 'foot_l', 'leg_l')
    torso_P, torso_C = S('torso')
    # joints, falling back to geometry when the rig lacks them
    sh = first(J, 'UpperArm.L', 'arm-left'); 
    if sh is None: sh = arm_P[np.argmin(arm_P[:, 0])]
    sh[0] = abs(sh[0])
    hip = first(J, 'UpperLeg.L', 'leg-left', 'L.UpperLeg'); hip[0] = abs(hip[0])
    neck = first(J, 'Neck'); head = first(J, 'Head', 'head')
    if neck is None: neck = np.array([0, head[1], head[2]]) if head is not None else None
    tip = far(arm_P, sh, arm_P.mean(0) - sh, 99)
    elbow = first(J, 'LowerArm.L'); wrist = first(J, 'Wrist.L', 'Palm.L', 'Fist.L', 'Hand.L')
    if elbow is not None: elbow[0] = abs(elbow[0])
    if wrist is not None: wrist[0] = abs(wrist[0])
    if elbow is None: elbow = sh + 0.5 * (tip - sh)
    if wrist is None:
        hp, _ = S('hand_l')
        if len(hp) > 10:
            u = (tip - elbow) / np.linalg.norm(tip - elbow)
            wrist = elbow + u * np.percentile((hp - elbow) @ u, 5)
        else: wrist = sh + 0.8 * (tip - sh)
    knee = first(J, 'LowerLeg.L', 'L.DownLeg'); ankle = first(J, 'Foot.L')
    if knee is not None: knee[0] = abs(knee[0])
    if ankle is not None: ankle[0] = abs(ankle[0])
    foot_P, foot_C = S('foot_l')
    if ankle is None:
        low = leg_P[leg_P[:, 2] < 0.12 * (hip[2])]
        ankle = np.array([np.median(low[:, 0]), np.median(low[:, 1]), 0.1 * hip[2]]) if len(low) else hip * [1, 1, 0.1]
    if knee is None: knee = hip + 0.5 * (ankle - hip)
    if len(foot_P) < 10:
        foot_P = leg_P[leg_P[:, 2] < ankle[2] * 1.2]; foot_C = None
    # neutral stance: the foot points straight forward (-y) whatever the source's rest pose
    fl = foot_P[:, :2] - foot_P[:, :2].mean(0)
    ev = np.linalg.eigh(np.cov(fl.T))[1][:, -1]
    proj = fl @ ev; flen = np.percentile(proj, 98) - np.percentile(proj, 2)
    toe = np.array([ankle[0], ankle[1] - 0.75 * flen, max(np.percentile(foot_P[:, 2], 30), 0.02)])
    fz = foot_P.copy(); 
    # rotate the source foot into the forward direction so its sections measure the real width
    ang = np.arctan2(ev[0], -ev[1]) if (fl @ ev).max() > 0 else 0.0
    d0 = (foot_P[:, :2] - ankle[:2]) @ ev
    if np.percentile(d0, 98) < -np.percentile(d0, 2): ev = -ev
    ang = np.arctan2(ev[0], -ev[1])
    c, s_ = np.cos(-ang), np.sin(-ang)
    rel = foot_P[:, :2] - ankle[:2]
    fz[:, 0] = ankle[0] + rel[:, 0] * c - rel[:, 1] * s_
    fz[:, 1] = ankle[1] + rel[:, 0] * s_ + rel[:, 1] * c
    foot_P = fz
    head_base = head if head is not None else np.array([0, 0, head_P[:, 2].min()])
    neck_base = neck
    top = np.array([0, np.median(head_P[:, 1]), np.percentile(head_P[:, 2], 99.5)])
    hips_c = np.array([0, np.median(torso_P[:, 1]), hip[2]])
    pelvis_low = np.array([0, hips_c[1], max(hip[2] - 0.6 * hip[0], np.percentile(torso_P[:, 2], 1))])
    limbs = []
    def colour(Pl, Cl, a, b):
        if Cl is None or len(Cl) == 0: return '#b0b0b0'
        u = b - a; L = np.linalg.norm(u)
        t = (Pl - a) @ (u / L) / L
        m = (t > -0.1) & (t < 1.1)
        return hexcol(Cl[m] if m.sum() > 5 else Cl)
    def add(name, Pl, Cl, a, b, n=3, half=0.3, inset=(False, False), ts=None):
        if ts is None:
            pts, r, dp = chain(Pl, a, b, n, half)
        else:
            pts, r, dp = [], [], []
            for t in ts:
                c, rr, d = section(Pl, a, b, t, half); pts.append(c); r.append(rr); dp.append(d)
        u = (b - a) / np.linalg.norm(b - a)
        if inset[0]:
            pts[0] = pts[0] + u * (((a - pts[0]) @ u) + r[0])
        if inset[1]:
            pts[-1] = pts[-1] + u * (((b - pts[-1]) @ u) - r[-1])
            if (pts[-1] - pts[0]) @ u < 0: pts[-1] = pts[0].copy()
        if name.startswith('Foot'):
            r = [float((x * (1 + d)) / 2) for x, d in zip(r, dp)]; dp = [1.0] * len(r)
        limbs.append({'name': name, 'path': [list(map(float, p)) for p in pts], 'radii': [float(x) for x in r],
                      'depth': [float(min(max(x, 0.3), 2.0)) for x in dp], 'color': colour(Pl, Cl, a, b)})
    # torso split into pelvis and chest so shirt and trousers keep their colours
    abd = first(J, 'Abdomen', 'Spine', 'torso')
    waist_z = abd[2] if abd is not None and hip[2] < abd[2] < neck_base[2] else hip[2] + 0.35 * (neck_base[2] - hip[2])
    ws = np.array([0, hips_c[1], waist_z])
    sel = torso_P[:, 2] <= waist_z + 0.02
    add('Hips', torso_P, torso_C, pelvis_low, ws, 3, 0.35)
    tp_top = np.array([0, hips_c[1], min(neck_base[2], max(sh[2], ws[2] + 0.05))])
    add('Chest', torso_P, torso_C, ws, tp_top, 4, 0.22)
    ch = limbs[-1]; ch['path'][-1][2] -= 0.7 * ch['radii'][-1]
    if ch['path'][-1][2] < ch['path'][-2][2]: ch['path'][-1][2] = ch['path'][-2][2] + 0.01
    neck_P, neck_C = S('neck')
    if len(neck_P) < 12:
        neck_P = np.r_[torso_P[torso_P[:, 2] > neck_base[2] - 0.02], head_P[head_P[:, 2] < head_base[2] + 0.03]]
        neck_C = None
    if head_base[2] - tp_top[2] > 0.015:
        add('Neck', neck_P, neck_C, neck_base, head_base, half=0.25, ts=[0.5, 0.5])
        nk = limbs[-1]; nk['path'] = [list(map(float, tp_top * [0, 1, 1] + [0, 0, 0])), list(map(float, head_base))]
        hr = section(head_P, np.array([0, top[1], np.percentile(head_P[:, 2], 1)]), top, 0.5, 0.2)[1]
        nk['radii'] = [float(min(nk['radii'][0], 0.72 * hr))] * 2; nk['depth'] = [float(min(max(nk['depth'][0], 0.8), 1.2))] * 2
    hb = np.array([0, top[1], np.percentile(head_P[:, 2], 1)])
    add('Head', head_P, head_C, hb, top, half=0.2, inset=(True, True), ts=[0.2, 0.5, 0.8])
    ua_P, ua_C = S('upperarm_l', 'arm_l'); la_P, la_C = S('lowerarm_l', 'arm_l'); h_P, h_C = S('hand_l', 'arm_l')
    add('UpperArm.L', ua_P, ua_C, sh, elbow, 3)
    add('LowerArm.L', la_P, la_C, elbow, wrist, 3)
    htip = far(h_P, wrist, wrist - elbow, 99)
    add('Hand.L', h_P, h_C, wrist, htip, half=0.3, inset=(False, True), ts=[0.0, 0.45, 0.85])
    ul_P, ul_C = S('upperleg_l', 'leg_l'); ll_P, ll_C = S('lowerleg_l', 'leg_l')
    add('UpperLeg.L', ul_P, ul_C, hip, knee, 3)
    add('LowerLeg.L', ll_P, ll_C, knee, ankle, 3)
    add('Foot.L', foot_P, foot_C, ankle, toe, half=0.3, inset=(False, True), ts=[0.0, 0.5, 0.85])
    # straighten the legs under the hip: stride and crouch rest poses become a neutral stance
    dyk, dya = hip[1] - knee[1], hip[1] - ankle[1]
    for l in limbs:
        n = len(l['path'])
        for i, p in enumerate(l['path']):
            t = i / max(n - 1, 1)
            if l['name'] == 'UpperLeg.L': p[1] += dyk * t
            elif l['name'] == 'LowerLeg.L': p[1] += dyk + (dya - dyk) * t
            elif l['name'] == 'Foot.L': p[1] += dya
    # straighten the elbows front to back: forearms continue the upper arm's line seen from the side
    def rot(a, b):
        a = a / np.linalg.norm(a); b = b / np.linalg.norm(b); v = np.cross(a, b); c = a @ b
        if np.linalg.norm(v) < 1e-9: return np.eye(3)
        K_ = np.array([[0, -v[2], v[1]], [v[2], 0, -v[0]], [-v[1], v[0], 0]])
        return np.eye(3) + K_ + K_ @ K_ * (1 / (1 + c))
    byname = {l['name']: l for l in limbs}
    ua, la = byname['UpperArm.L'], byname['LowerArm.L']
    e = np.array(la['path'][0]); u = np.array(ua['path'][-1]) - np.array(ua['path'][0]); f = np.array(la['path'][-1]) - e
    uxz = np.hypot(u[0], u[2]); fxz = np.hypot(f[0], f[2])
    want = np.array([f[0], u[1] / max(uxz, 1e-6) * fxz, f[2]])
    R = rot(f, want)
    for n in ('LowerArm.L', 'Hand.L'):
        byname[n]['path'] = [list(map(float, e + R @ (np.array(p) - e))) for p in byname[n]['path']]
    # mirror left limbs to the right
    for l in list(limbs):
        if l['name'].endswith('.L'):
            m = dict(l); m['name'] = l['name'][:-2] + '.R'; m['path'] = [[-p[0], p[1], p[2]] for p in l['path']]
            limbs.append(m)
    arm = np.array(limbs[[l['name'] for l in limbs].index('LowerArm.L')]['path'][-1]) - np.array(limbs[[l['name'] for l in limbs].index('UpperArm.L')]['path'][0])
    angle = float(np.degrees(np.arctan2(-arm[2], abs(arm[0]))))
    heads = 1.0 / (top[2] - limbs[[l['name'] for l in limbs].index('Head')]['path'][0][2] + 1e-9)
    return limbs, angle, (top[2]-neck_base[2])

def rnd(x):
    if isinstance(x, float): return round(x, 3)
    if isinstance(x, list): return [rnd(v) for v in x]
    if isinstance(x, dict): return {k: rnd(v) for k, v in x.items()}
    return x

if __name__ == '__main__':
    limbs, angle, headlen = fit(sys.argv[1])
    out = {'arm_angle': round(angle, 1), 'head_share': round(float(headlen), 3), 'limbs': rnd(limbs)}
    json.dump(out, open(sys.argv[2], 'w'))
    print(sys.argv[1], 'arm angle', round(angle, 1), 'head share', round(float(headlen), 3), 'heads tall', round(1/float(headlen), 2))
