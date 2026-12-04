# Humanoid starting bodies

`data/humanoids.json` holds the bodies behind the `humanoid` op. Each is a set of `skin` limbs (one
per game-engine humanoid bone: Hips, Chest, Neck, Head, UpperArm, LowerArm, Hand, UpperLeg,
LowerLeg, Foot, .L and .R) fitted to a free CC0 model, normalised to height 1, feet on z = 0,
facing -y. Only the fitted numbers and the source's flat colours are kept; no mesh is copied.

## Sources (all CC0 1.0)

| Bodies | Source | Where it came from |
| --- | --- | --- |
| adult_male, adult_female, heavy_male, heavy_female, muscular_male, athletic_female, slim_male, child, elder | MakeHuman 1.x base mesh hm08, macro targets (`targets/macrodetails`), `rigs/default.mhskel` and `default_weights.mhw` | github.com/makehumancommunity/makehuman (assets released as CC0 in September 2020, LICENSE.md § C) |
| stylised_hero (Adventurer), stylised_heroine (Hooded adventurer), chibi (Soldier), big_head_cartoon (Pirate), brute (Orc brute), hunched_zombie (Zombie), creature_biped (Yeti) | Quaternius, quaternius.com | npm `@netforge/asset-library-files` 0.2.0, `library/lowpoly/*.glb`; its NOTICE records each model's Poly Pizza page stating Public Domain (CC0) |
| blocky_male (character-male-a), blocky_female (character-female-a) | Kenney Mini Characters 1.0, kenney.nl/assets/mini-characters | the same npm package; the archive's License.txt says CC0 |

Weapons, backpacks, pets and eyelids are left out of the fit. Heavy and muscular MakeHuman bodies
push the weight/muscle targets past 1 (1.4 to 1.8) so the builds read apart at game scale.

## Regenerate

```sh
pip install numpy pillow pygltflib; npm i @gltf-transform/cli
# Quaternius/Kenney: decode meshopt, then extract bind-pose vertices, parts and colours
gltf-transform copy in.glb a.glb && gltf-transform dequantize a.glb deq/adventurer.glb
python3 gltf_extract.py deq/adventurer.glb samples/adventurer.json "Backpack,Sword,Weapon,Pistol"
# MakeHuman: base.obj, default.mhskel, default_weights.mhw (as w.mhw) and the targets in $MH_DATA/t/
MH_DATA=mh python3 mh_extract.py male young averagemuscle averageweight samples/mh_male.json
python3 fit.py samples/mh_male.json fits/mh_male.json      # per sample
python3 bundle.py fits ../../data/humanoids.json            # names, sources, heads tall
python3 cloud.py check.png part samples/*.json              # point clouds by part, to eyeball
```
