"""MakeHuman (CC0) body for a macro setting: base mesh + targets, joints from the default skeleton, parts from its weights. Output in kiln axes."""
import os, sys, json, re, numpy as np
sys.path.insert(0, os.path.dirname(__file__))
from gltf_extract import part_of
D=os.environ.get('MH_DATA', 'mh') + '/'
V=[]; groups={}; cur=None; body=set()
for line in open(D+'base.obj'):
    if line.startswith('v '): V.append([float(x) for x in line.split()[1:4]])
    elif line.startswith('g '): cur=line.split()[1]
    elif line.startswith('f ') and cur=='body':
        for t in line.split()[1:]: body.add(int(t.split('/')[0])-1)
    elif line.startswith('f ') and cur and cur.startswith('joint-'):
        groups.setdefault(cur,set()).update(int(t.split('/')[0])-1 for t in line.split()[1:])
V=np.array(V)
def target(name, w):
    for line in open(D+'t/'+name+'.target'):
        if line[0] in '#\n': continue
        i,x,y,z=line.split(); V[int(i)]+=w*np.array([float(x),float(y),float(z)])
gender, age, muscle, weight = sys.argv[1:5]; out=sys.argv[5]
for r in ('african','asian','caucasian'): target(f'{r}-{gender}-{age}', 1/3)
target(f'universal-{gender}-{age}-{muscle}-{weight}', float(sys.argv[6]) if len(sys.argv)>6 else 1.0)
sk=json.load(open(D+'default.mhskel'))
def jpos(ref):
    ids=sk['joints'][ref]; return V[ids].mean(0)
bones={}
for b,info in sk['bones'].items(): bones[b]=(jpos(info['head']), jpos(info['tail']))
wt=json.load(open(D+'w.mhw'))['weights']
dom={}; 
for b,lst in wt.items():
    for i,w in lst:
        if i not in dom or w>dom[i][1]: dom[i]=(b,w)
MAP={'spine05':'torso','spine04':'torso','spine03':'torso','spine02':'torso','spine01':'torso','root':'torso','pelvis.L':'torso','pelvis.R':'torso','clavicle.L':'torso','clavicle.R':'torso','breast.L':'torso','breast.R':'torso','neck01':'neck','neck02':'neck','neck03':'neck','shoulder01.L':'upperarm_l','shoulder01.R':'upperarm_r','upperarm01.L':'upperarm_l','upperarm02.L':'upperarm_l','upperarm01.R':'upperarm_r','upperarm02.R':'upperarm_r','lowerarm01.L':'lowerarm_l','lowerarm02.L':'lowerarm_l','lowerarm01.R':'lowerarm_r','lowerarm02.R':'lowerarm_r','upperleg01.L':'upperleg_l','upperleg02.L':'upperleg_l','upperleg01.R':'upperleg_r','upperleg02.R':'upperleg_r','lowerleg01.L':'lowerleg_l','lowerleg02.L':'lowerleg_l','lowerleg01.R':'lowerleg_r','lowerleg02.R':'lowerleg_r'}
def part(b):
    if b in MAP: return MAP[b]
    if re.match(r'(wrist|finger|metacarpal)',b): return 'hand_'+b[-1].lower()
    if re.match(r'(foot|toe)',b): return 'foot_'+b[-1].lower()
    return 'head'
idx=sorted(body)
P=V[idx]; parts=[part(dom.get(i,('spine03',0))[0]) for i in idx]
def K(p): return [float(p[0]),float(-p[2]),float(p[1])]
J={}
names={'Hips':('spine05',0),'Abdomen':('spine03',0),'Chest':('spine02',0),'Neck':('neck01',0),'Head':('head',0),
 'UpperArm.L':('upperarm01.L',0),'LowerArm.L':('lowerarm01.L',0),'Wrist.L':('wrist.L',0),
 'UpperArm.R':('upperarm01.R',0),'LowerArm.R':('lowerarm01.R',0),'Wrist.R':('wrist.R',0),
 'UpperLeg.L':('upperleg01.L',0),'LowerLeg.L':('lowerleg01.L',0),'Foot.L':('foot.L',0),
 'UpperLeg.R':('upperleg01.R',0),'LowerLeg.R':('lowerleg01.R',0),'Foot.R':('foot.R',0)}
for n,(b,e) in names.items(): J[n]=K(bones[b][e])
Pk=np.c_[P[:,0],-P[:,2],P[:,1]]; Pk[:,2]-=Pk[:,2].min()
zmin=np.c_[V[:,0],-V[:,2],V[:,1]][idx][:,2].min()
for n in J: J[n][2]-=float(zmin)
skin=[0.80,0.60,0.47]
json.dump({'positions':Pk.round(5).tolist(),'parts':parts,'colors':[skin]*len(idx),'joints':J},open(out,'w'))
print(out,len(idx),'height',Pk[:,2].max().round(3))
