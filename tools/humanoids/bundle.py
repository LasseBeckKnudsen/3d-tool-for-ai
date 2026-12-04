import json, hashlib
import os, sys
FITS = sys.argv[1] if len(sys.argv) > 1 else 'fits'
OUT = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(__file__), '..', '..', 'data', 'humanoids.json')
MH = {'pack': 'MakeHuman 1.x base mesh (hm08), macro targets and default skeleton', 'author': 'MakeHuman team (Data Collection AB, Joel Palmius, Jonas Hauquier; original targets Manuel Bastioni)', 'url': 'https://github.com/makehumancommunity/makehuman', 'licence': 'CC0-1.0 (assets released as CC0 in September 2020, see LICENSE.md in that repository)'}
QU = {'pack': 'Quaternius animated characters (low-poly, rigged)', 'author': 'Quaternius', 'url': 'https://quaternius.com', 'licence': 'CC0-1.0 (copy from the npm package @netforge/asset-library-files 0.2.0, whose NOTICE records each model page stating Public Domain CC0)'}
KE = {'pack': 'Kenney Mini Characters 1.0', 'author': 'Kenney', 'url': 'https://kenney.nl/assets/mini-characters', 'licence': 'CC0-1.0 (the archive License.txt; copy from the npm package @netforge/asset-library-files 0.2.0)'}
T = [
 ('adult_male', 'mh_male', 'realistic', 'average adult man', MH, 'male young, average muscle and weight'),
 ('adult_female', 'mh_female', 'realistic', 'average adult woman, wider hips, narrower shoulders', MH, 'female young, average muscle and weight'),
 ('heavy_male', 'mh_heavy', 'realistic', 'heavy-set man: round belly, thick limbs', MH, 'male young, max weight target at 1.6'),
 ('heavy_female', 'mh_heavy_f', 'realistic', 'heavy-set woman: full hips and thighs', MH, 'female young, max weight target at 1.6'),
 ('muscular_male', 'mh_muscular', 'realistic', 'muscular man: broad chest, thick arms and thighs', MH, 'male young, max muscle and weight target at 1.4'),
 ('athletic_female', 'mh_athletic_f', 'realistic', 'lean athletic woman', MH, 'female young, max muscle, min weight'),
 ('slim_male', 'mh_slim', 'realistic', 'thin, lanky man', MH, 'male young, min muscle and weight'),
 ('child', 'mh_child', 'realistic', 'child of about ten: bigger head share, short limbs', MH, 'male child, average'),
 ('elder', 'mh_elder', 'realistic', 'older adult: softer chest, slight stoop', MH, 'male old, average'),
 ('stylised_hero', 'adventurer', 'stylised', 'game hero: slightly big head and hands', QU, 'Adventurer, backpack left out'),
 ('stylised_heroine', 'hooded_adventurer', 'stylised', 'game heroine: slim limbs, hood volume on the head', QU, 'Hooded adventurer, sword left out'),
 ('chibi', 'soldier', 'stylised', 'chibi: huge head, stubby legs, big gloves', QU, 'Soldier, weapons left out'),
 ('big_head_cartoon', 'pirate', 'stylised', 'cartoon: very big head and hat volume, short body', QU, 'Pirate captain, parrot and cutlass left out'),
 ('brute', 'orc_brute', 'stylised', 'brute: big hunched head, massive arms and hands, short legs', QU, 'Orc brute, weapon left out'),
 ('hunched_zombie', 'zombie', 'stylised', 'cartoon zombie: big head, long dangling arms', QU, 'Zombie, eyelids left out'),
 ('creature_biped', 'yeti', 'stylised', 'big furry biped: wide body, long thick arms, small legs', QU, 'Yeti'),
 ('blocky_male', 'mini_male_a', 'blocky', 'toy figure: big boxy head, arms straight out', KE, 'character-male-a'),
 ('blocky_female', 'mini_female_a', 'blocky', 'toy figure: big head with hair volume, arms straight out', KE, 'character-female-a'),
]
out = []
for name, fit, style, desc, src, detail in T:
    f = json.load(open(FITS + f'/{fit}.json'))
    L = {l['name']: l for l in f['limbs']}
    h = L['Head']; top = h['path'][-1][2] + h['radii'][-1]; bot = h['path'][0][2] - h['radii'][0]
    heads = round(1 / (top - bot), 1)
    out.append({'name': name, 'style': style, 'about': desc, 'heads': heads, 'arms': f['arm_angle'],
                'source': dict(src, model=detail), 'limbs': f['limbs']})
json.dump({'note': 'Humanoid starting bodies fitted from CC0 models: one skin limb per engine humanoid bone, height 1, feet on z = 0, facing -y. Regenerate with the scripts in tools/humanoids/.', 'templates': out}, open(OUT, 'w'), separators=(',', ':'))
for t in out: print(t['name'], t['heads'], t['arms'])
