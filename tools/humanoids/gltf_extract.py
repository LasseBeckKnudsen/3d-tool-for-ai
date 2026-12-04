"""Bind-pose skinned vertices of a glTF humanoid, with each vertex's canonical part and colour, in kiln axes (Z up, front -Y)."""
import sys, json, re, io
import numpy as np, pygltflib
from PIL import Image

def acc(g, blob, i):
    a = g.accessors[i]; bv = g.bufferViews[a.bufferView]
    n = {'SCALAR':1,'VEC2':2,'VEC3':3,'VEC4':4,'MAT4':16}[a.type]
    dt = {5126:np.float32,5121:np.uint8,5123:np.uint16,5125:np.uint32,5120:np.int8,5122:np.int16}[a.componentType]
    stride = bv.byteStride or n*np.dtype(dt).itemsize
    off = (bv.byteOffset or 0) + (a.byteOffset or 0)
    raw = np.frombuffer(blob, dtype=np.uint8, count=stride*(a.count-1)+n*np.dtype(dt).itemsize, offset=off)
    out = np.lib.stride_tricks.as_strided(raw[:0].view(dt) if False else np.frombuffer(blob, dtype=dt, count=0), shape=(0,)) if False else None
    rows = np.stack([np.frombuffer(blob, dtype=dt, count=n, offset=off+k*stride) for k in range(a.count)])
    if a.normalized:
        rows = rows.astype(np.float64) / np.iinfo(dt).max
    return rows.astype(np.float64)

def local(nd):
    if nd.matrix: return np.array(nd.matrix).reshape(4,4).T
    T = np.eye(4); 
    t = nd.translation or [0,0,0]; r = nd.rotation or [0,0,0,1]; s = nd.scale or [1,1,1]
    x,y,z,w = r
    R = np.array([[1-2*(y*y+z*z),2*(x*y-z*w),2*(x*z+y*w)],[2*(x*y+z*w),1-2*(x*x+z*z),2*(y*z-x*w)],[2*(x*z-y*w),2*(y*z+x*w),1-2*(x*x+y*y)]])
    T[:3,:3] = R*np.array(s); T[:3,3] = t
    return T

def part_of(name):
    n = name.lower().replace('_','.')
    side = 'l' if re.search(r'(\.l$|\.l\.|left|^l\.)', n) else ('r' if re.search(r'(\.r$|\.r\.|right|^r\.)', n) else '')
    if re.search(r'upperarm|shoulder|clavicle|^arm', n): p='upperarm' if 'upperarm' in n or 'shoulder' in n or 'clavicle' in n else 'arm'
    elif re.search(r'lowerarm|forearm', n): p='lowerarm'
    elif re.search(r'wrist|hand|palm|fist|finger|thumb|index|middle|ring|pinky|metacarp', n): p='hand'
    elif re.search(r'upperleg|thigh|^l\.upperleg|^r\.upperleg', n): p='upperleg'
    elif re.search(r'lowerleg|shin|calf|downleg', n): p='lowerleg'
    elif re.search(r'foot|toe|^pt\.', n): p='foot'
    elif re.search(r'^leg', n): p='leg'
    elif re.search(r'neck', n): p='neck'
    elif re.search(r'head|eye|jaw|tongue|ear|hair|mouth|brow', n): p='head'
    elif re.search(r'chest|torso|spine|abdomen|body|hips|pelvis|root|bone', n): p='torso'
    else: p='torso'
    if p in ('upperarm','lowerarm','hand','upperleg','lowerleg','foot','arm','leg'):
        return p + '_' + (side or 'l')
    return p

def tex_sampler(g, blob, mat):
    pbr = mat.pbrMetallicRoughness
    base = np.array((pbr.baseColorFactor or [1,1,1,1])[:3])
    if pbr.baseColorTexture is None: return base, None
    img = g.images[g.textures[pbr.baseColorTexture.index].source]
    bv = g.bufferViews[img.bufferView]
    im = Image.open(io.BytesIO(blob[(bv.byteOffset or 0):(bv.byteOffset or 0)+bv.byteLength])).convert('RGB')
    arr = np.asarray(im).astype(np.float64)/255.0
    # sRGB texels to linear so they combine with the factor like the renderer does
    arr = np.where(arr<=0.04045, arr/12.92, ((arr+0.055)/1.055)**2.4)
    return base, arr

def extract(path, skip=()):
    g = pygltflib.GLTF2().load(path); blob = g.binary_blob()
    parent = {}
    for i,nd in enumerate(g.nodes):
        for c in nd.children or []: parent[c] = i
    W = {}
    def world(i):
        if i in W: return W[i]
        m = local(g.nodes[i]); 
        if i in parent: m = world(parent[i]) @ m
        W[i] = m; return m
    P=[]; PART=[]; COL=[]; joints={}
    for ni,nd in enumerate(g.nodes):
        if nd.mesh is None: continue
        mesh = g.meshes[nd.mesh]
        if any(s.lower() in (mesh.name or '').lower() or s.lower() in (nd.name or '').lower() for s in skip): continue
        skin = g.skins[nd.skin] if nd.skin is not None else None
        for prim in mesh.primitives:
            pos = acc(g, blob, prim.attributes.POSITION)
            if skin is not None:
                J = acc(g, blob, prim.attributes.JOINTS_0).astype(int); Wt = acc(g, blob, prim.attributes.WEIGHTS_0)
                ibm = acc(g, blob, skin.inverseBindMatrices).reshape(-1,4,4).transpose(0,2,1)
                mats = np.stack([world(j) @ ibm[k] for k,j in enumerate(skin.joints)])
                ph = np.c_[pos, np.ones(len(pos))]
                out = np.zeros((len(pos),3))
                for k in range(4):
                    out += Wt[:,k:k+1] * np.einsum('nij,nj->ni', mats[J[:,k]], ph)[:,:3]
                names = [g.nodes[j].name for j in skin.joints]
                dom = [part_of(names[J[v, np.argmax(Wt[v])]]) for v in range(len(pos))]
                for k,j in enumerate(skin.joints):
                    joints[g.nodes[j].name] = world(j)[:3,3].tolist()
            else:
                ph = np.c_[pos, np.ones(len(pos))]; out = (world(ni) @ ph.T).T[:,:3]
                dom = [part_of(nd.name or mesh.name or 'torso')]*len(pos)
            mat = g.materials[prim.material] if prim.material is not None else None
            if mat is None: col = np.tile([0.7,0.7,0.7], (len(pos),1))
            else:
                base, arr = tex_sampler(g, blob, mat)
                if arr is None or prim.attributes.TEXCOORD_0 is None: col = np.tile(base, (len(pos),1))
                else:
                    uv = acc(g, blob, prim.attributes.TEXCOORD_0)
                    h,w,_ = arr.shape
                    x = np.clip((uv[:,0]%1.0)*w, 0, w-1).astype(int); y = np.clip((uv[:,1]%1.0)*h, 0, h-1).astype(int)
                    col = arr[y,x]*base
            P.append(out); PART += dom; COL.append(col)
    P = np.concatenate(P); COL = np.concatenate(COL)
    # glTF Y-up, +Z front -> kiln Z-up, -Y front
    k = np.c_[P[:,0], -P[:,2], P[:,1]]
    jk = {n:[p[0],-p[2],p[1]] for n,p in joints.items()}
    return k, PART, COL, jk

if __name__ == '__main__':
    src, out = sys.argv[1], sys.argv[2]
    skip = sys.argv[3].split(',') if len(sys.argv)>3 and sys.argv[3] else ()
    k, part, col, jk = extract(src, skip)
    json.dump({'positions':k.round(5).tolist(),'parts':part,'colors':col.round(4).tolist(),'joints':jk}, open(out,'w'))
    from collections import Counter
    print(src, len(k), dict(Counter(part)), 'z', k[:,2].min().round(3), k[:,2].max().round(3))
