// BeichenMC 3D Replay Viewer — WebGL 2 + beichen_replay_wasm.wasm
// Features:
//  - Official Minecraft 26.3 block & item textures streamed via HTTP Range from
//    Mojang's client.jar and cached in IndexedDB (instant CC0 fallback while loading).
//  - Real Minecraft / NameMC 64x64 player skins UV-mapped onto animated 3D limbs
//    (head + hat overlay, torso, swinging arms & legs).
//  - Real 3D equipped armor plates (helmet, chestplate, leggings, boots) and
//    3D official-texture held main-hand + off-hand items + live Loadout HUD.
//  - Bidirectional block-delta scrubbing, Y-cut cave slicing, 3D trails, border & kills.

import { MojangTexturePack } from './mojang-textures.js?v=20261204';

const DESC_INTS = 11;
const POSE_FLOATS = 19;
const PROJ_FLOATS = 7;
const MOB_FLOATS = 9;
const VERTEX_FLOATS = 6;

const MOB_FLAG_HURT = 1 << 0;
const MOB_FLAG_BABY = 1 << 1;
const MOB_FLAG_ON_FIRE = 1 << 2;

const PROJ_FIREBALL = 11;
const PROJ_SMALL_FIREBALL = 12;
const PROJ_SHULKER_BULLET = 13;
const PROJ_DRAGON_FIREBALL = 14;

// Compact PvE Mob visual registry (matches beichen-replay `mob_kind` IDs 0..32)
const MOB_DEFS = {
  0:  { name: 'Mob',              arch: 'humanoid', head: [0.60,0.62,0.65], body: [0.45,0.48,0.52], limb: [0.38,0.40,0.44], h: 1.85 },
  1:  { name: 'Piglin',           arch: 'piglin',   tex: 'piglin/piglin.png',              head: [0.92,0.68,0.56], body: [0.46,0.30,0.20], limb: [0.84,0.60,0.48], accent: [0.95,0.82,0.28], weapon: 'golden_sword', h: 1.90 },
  2:  { name: 'Piglin Brute',     arch: 'piglin',   tex: 'piglin/piglin_brute.png',        head: [0.88,0.60,0.48], body: [0.16,0.14,0.16], limb: [0.22,0.19,0.22], accent: [0.98,0.82,0.22], boss: true, weapon: 'golden_axe', h: 1.95 },
  3:  { name: 'Hoglin',           arch: 'hoglin',   tex: 'hoglin/hoglin.png',              head: [0.76,0.46,0.38], body: [0.70,0.42,0.35], limb: [0.58,0.34,0.28], accent: [0.94,0.92,0.84], h: 1.40 },
  4:  { name: 'Zombified Piglin', arch: 'piglin',   tex: 'piglin/zombified_piglin.png',    head: [0.72,0.62,0.52], body: [0.45,0.58,0.34], limb: [0.62,0.56,0.44], accent: [0.95,0.82,0.28], weapon: 'golden_sword', h: 1.90 },
  5:  { name: 'Magma Cube',       arch: 'magmacube',tex: 'slime/magmacube.png',            head: [0.22,0.08,0.06], body: [0.98,0.42,0.08], limb: [0.24,0.10,0.08], h: 1.10 },
  6:  { name: 'Blaze',            arch: 'blaze',    tex: 'blaze/blaze.png',                head: [0.98,0.84,0.24], body: [0.86,0.52,0.12], limb: [1.00,0.88,0.30], h: 1.80 },
  7:  { name: 'Wither Skeleton',  arch: 'skeleton', tex: 'skeleton/wither_skeleton.png',   head: [0.16,0.16,0.18], body: [0.14,0.14,0.16], limb: [0.18,0.18,0.20], weapon: 'stone_sword', h: 2.38 },
  8:  { name: 'Skeleton',         arch: 'skeleton', tex: 'skeleton/skeleton.png',          head: [0.86,0.86,0.82], body: [0.80,0.80,0.76], limb: [0.76,0.76,0.72], weapon: 'bow', h: 1.95 },
  9:  { name: 'Ghast',            arch: 'ghast',    tex: 'ghast/ghast.png',                head: [0.94,0.94,0.96], body: [0.86,0.86,0.90], limb: [0.82,0.82,0.86], boss: true, h: 4.00 },
  10: { name: 'Guardian',         arch: 'guardian', tex: 'guardian/guardian.png',          head: [0.36,0.64,0.58], body: [0.30,0.56,0.52], limb: [0.84,0.56,0.36], h: 1.05 },
  11: { name: 'Elder Guardian',   arch: 'guardian', tex: 'guardian/guardian_elder.png',    head: [0.82,0.80,0.76], body: [0.74,0.72,0.68], limb: [0.46,0.44,0.56], boss: true, scale: 2.1, h: 2.10 },
  12: { name: 'Warden',           arch: 'warden',   tex: 'warden/warden.png',              head: [0.06,0.22,0.26], body: [0.05,0.16,0.20], limb: [0.07,0.20,0.24], accent: [0.18,0.92,0.92], boss: true, h: 2.90 },
  13: { name: 'Breeze',           arch: 'breeze',   tex: 'breeze/breeze.png',              head: [0.68,0.72,0.88], body: [0.62,0.88,0.96], limb: [0.82,0.96,1.00], h: 1.75 },
  14: { name: 'Bogged',           arch: 'skeleton', tex: 'skeleton/bogged.png',            head: [0.48,0.56,0.42], body: [0.42,0.50,0.38], limb: [0.38,0.46,0.34], weapon: 'bow', h: 1.95 },
  15: { name: 'Zombie',           arch: 'humanoid', tex: 'zombie/zombie.png',              head: [0.32,0.56,0.28], body: [0.16,0.56,0.62], limb: [0.24,0.28,0.58], armsOut: true, h: 1.90 },
  16: { name: 'Husk',             arch: 'humanoid', tex: 'zombie/husk.png',                head: [0.64,0.56,0.40], body: [0.54,0.46,0.32], limb: [0.46,0.38,0.28], armsOut: true, h: 1.95 },
  17: { name: 'Stray',            arch: 'skeleton', tex: 'skeleton/stray.png',             head: [0.58,0.68,0.72], body: [0.40,0.48,0.52], limb: [0.52,0.62,0.66], weapon: 'bow', h: 1.95 },
  18: { name: 'Spider',           arch: 'spider',   tex: 'spider/spider.png',              head: [0.20,0.18,0.20], body: [0.16,0.14,0.16], limb: [0.12,0.10,0.12], h: 0.90 },
  19: { name: 'Cave Spider',      arch: 'spider',   tex: 'spider/cave_spider.png',         head: [0.08,0.28,0.30], body: [0.06,0.22,0.24], limb: [0.05,0.18,0.20], scale: 0.68, h: 0.65 },
  20: { name: 'Silverfish',       arch: 'cube',     tex: 'silverfish/silverfish.png',      head: [0.55,0.58,0.60], body: [0.46,0.48,0.52], limb: [0.40,0.42,0.46], scale: 0.55, h: 0.45 },
  21: { name: 'Shulker',          arch: 'shulker',  tex: 'shulker/shulker_purple.png',     head: [0.92,0.88,0.78], body: [0.56,0.32,0.60], limb: [0.48,0.24,0.52], h: 1.05 },
  22: { name: 'Enderman',         arch: 'enderman', tex: 'enderman/enderman.png',          head: [0.08,0.08,0.10], body: [0.06,0.06,0.08], limb: [0.07,0.07,0.09], accent: [0.88,0.36,1.00], h: 2.90 },
  23: { name: 'Ender Dragon',     arch: 'dragon',   tex: 'enderdragon/dragon.png',         head: [0.10,0.09,0.12], body: [0.08,0.07,0.10], limb: [0.18,0.12,0.24], accent: [0.92,0.28,0.98], boss: true, h: 4.20 },
  24: { name: 'Endermite',        arch: 'cube',     tex: 'endermite/endermite.png',        head: [0.24,0.14,0.32], body: [0.34,0.20,0.44], limb: [0.20,0.12,0.28], scale: 0.45, h: 0.40 },
  25: { name: 'Iron Golem',       arch: 'golem',    tex: 'iron_golem/iron_golem.png',      head: [0.84,0.82,0.78], body: [0.88,0.86,0.82], limb: [0.78,0.76,0.72], accent: [0.32,0.58,0.24], h: 2.70 },
  26: { name: 'Villager',         arch: 'villager', tex: 'villager/villager.png',          head: [0.78,0.58,0.46], body: [0.48,0.30,0.18], limb: [0.40,0.24,0.14], h: 1.92 },
  27: { name: 'Slime',            arch: 'slime',    tex: 'slime/slime.png',                head: [0.42,0.82,0.36], body: [0.36,0.74,0.30], limb: [0.28,0.62,0.24], h: 1.00 },
  28: { name: 'Creeper',          arch: 'creeper',  tex: 'creeper/creeper.png',            head: [0.24,0.70,0.22], body: [0.20,0.62,0.18], limb: [0.16,0.52,0.14], h: 1.70 },
  29: { name: 'Pillager',         arch: 'villager', tex: 'illager/pillager.png',           head: [0.58,0.60,0.62], body: [0.34,0.22,0.24], limb: [0.26,0.24,0.28], weapon: 'crossbow', h: 1.92 },
  30: { name: 'Vindicator',       arch: 'villager', tex: 'illager/vindicator.png',         head: [0.58,0.60,0.62], body: [0.20,0.42,0.44], limb: [0.22,0.26,0.32], weapon: 'iron_axe', h: 1.92 },
  31: { name: 'Evoker',           arch: 'villager', tex: 'illager/evoker.png',             head: [0.58,0.60,0.62], body: [0.16,0.16,0.18], limb: [0.90,0.78,0.26], boss: true, h: 1.92 },
  32: { name: 'Witch',            arch: 'villager', tex: 'witch/witch.png',                head: [0.74,0.58,0.48], body: [0.26,0.14,0.34], limb: [0.14,0.42,0.22], h: 2.05 },
};

const IS_ARENA_VIEWER = location.pathname.includes('/arena-replay');
const IS_MATCH_VIEWER = location.pathname.includes('/match-replay');
const API_BASE = IS_MATCH_VIEWER
  ? './api/match-replay'
  : IS_ARENA_VIEWER
    ? './api/arena-replay'
    : './api/replay';
const backLink = document.querySelector('.replay-back');
if (IS_MATCH_VIEWER) {
  document.title = 'Replay 3D — BeichenMC';
  const rs = document.getElementById('recentSelect');
  if (rs && rs.options && rs.options[0]) {
    rs.options[0].textContent = 'Partidas recientes…';
    rs.title = 'Cambiar a otra partida reciente';
  }
  if (backLink) {
    backLink.href = './';
    backLink.textContent = '‹ Replays';
  }
} else if (IS_ARENA_VIEWER) {
  document.title = 'Replay 3D Arena — BeichenMC';
  const rs = document.getElementById('recentSelect');
  if (rs && rs.options && rs.options[0]) {
    rs.options[0].textContent = 'Rondas recientes…';
    rs.title = 'Cambiar a otra ronda reciente';
  }
  if (backLink) {
    backLink.href = './';
    backLink.textContent = '‹ Replays';
  }
} else if (backLink) {
  backLink.href = './';
  backLink.textContent = '‹ Replays';
}
const arenaBufferCache = new Map(); // sha256 -> ArrayBuffer
const VERTEX_STRIDE = VERTEX_FLOATS * 4;

const FLAG_ALIVE = 1 << 0;
const FLAG_SPECTATOR = 1 << 1;
const FLAG_SNEAKING = 1 << 2;
const FLAG_SPRINTING = 1 << 3;
const FLAG_SWINGING = 1 << 4;
const FLAG_USING_ITEM = 1 << 5;
const FLAG_ON_FIRE = 1 << 6;
const FLAG_ON_GROUND = 1 << 7;
const FLAG_USING_OFFHAND = 1 << 8;
const FLAG_HURT = 1 << 9;
const FLAG_DIM_SHIFT = 10;
const FLAG_DIM_MASK = 3 << FLAG_DIM_SHIFT;
const DIM_NAMES = ['overworld', 'nether', 'end'];
const DIM_LABELS = ['OW', 'NETHER', 'END'];

const PROJ_ARROW = 1;
const PROJ_SPECTRAL_ARROW = 2;
const PROJ_TRIDENT = 3;
const PROJ_ENDER_PEARL = 4;
const PROJ_SNOWBALL = 5;
const PROJ_EGG = 6;
const PROJ_SPLASH_POTION = 7;
const PROJ_WIND_CHARGE = 8;
const PROJ_PRIMED_TNT = 9;
const PROJ_FISHING_BOBBER = 10;

// --- Minimal 4x4 matrix math (column-major WebGL) ---
function mat4Perspective(fovyRad, aspect, near, far) {
  const f = 1.0 / Math.tan(fovyRad * 0.5);
  const nf = 1.0 / (near - far);
  return new Float32Array([
    f / aspect, 0, 0, 0,
    0, f, 0, 0,
    0, 0, (far + near) * nf, -1,
    0, 0, 2 * far * near * nf, 0,
  ]);
}

function mat4LookAt(eye, target, up) {
  let zx = eye[0] - target[0], zy = eye[1] - target[1], zz = eye[2] - target[2];
  let len = Math.hypot(zx, zy, zz) || 1;
  zx /= len; zy /= len; zz /= len;
  let xx = up[1] * zz - up[2] * zy;
  let xy = up[2] * zx - up[0] * zz;
  let xz = up[0] * zy - up[1] * zx;
  len = Math.hypot(xx, xy, xz) || 1;
  xx /= len; xy /= len; xz /= len;
  const yx = zy * xz - zz * xy;
  const yy = zz * xx - zx * xz;
  const yz = zx * xy - zy * xx;
  return new Float32Array([
    xx, yx, zx, 0,
    xy, yy, zy, 0,
    xz, yz, zz, 0,
    -(xx * eye[0] + xy * eye[1] + xz * eye[2]),
    -(yx * eye[0] + yy * eye[1] + yz * eye[2]),
    -(zx * eye[0] + zy * eye[1] + zz * eye[2]),
    1,
  ]);
}

function mat4Mul(a, b) {
  const out = new Float32Array(16);
  for (let c = 0; c < 4; c++) {
    const b0 = b[c * 4], b1 = b[c * 4 + 1], b2 = b[c * 4 + 2], b3 = b[c * 4 + 3];
    out[c * 4 + 0] = a[0] * b0 + a[4] * b1 + a[8] * b2 + a[12] * b3;
    out[c * 4 + 1] = a[1] * b0 + a[5] * b1 + a[9] * b2 + a[13] * b3;
    out[c * 4 + 2] = a[2] * b0 + a[6] * b1 + a[10] * b2 + a[14] * b3;
    out[c * 4 + 3] = a[3] * b0 + a[7] * b1 + a[11] * b2 + a[15] * b3;
  }
  return out;
}

function projectPoint(vp, x, y, z, w, h) {
  const cx = vp[0] * x + vp[4] * y + vp[8] * z + vp[12];
  const cy = vp[1] * x + vp[5] * y + vp[9] * z + vp[13];
  const cw = vp[3] * x + vp[7] * y + vp[11] * z + vp[15];
  if (cw <= 0.1) return null;
  const ndcX = cx / cw, ndcY = cy / cw;
  if (ndcX < -1.2 || ndcX > 1.2 || ndcY < -1.2 || ndcY > 1.2) return null;
  return { sx: (ndcX * 0.5 + 0.5) * w, sy: (0.5 - ndcY * 0.5) * h, depth: cw };
}

function hexToRgb01(hex) {
  const n = parseInt(hex.replace('#', ''), 16) || 0x38bdf8;
  return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
}

function fmtTicks(ticks) {
  const sec = Math.max(0, ticks / 20);
  const m = Math.floor(sec / 60);
  const s = (sec % 60).toFixed(1).padStart(4, '0');
  return `${m}:${s}`;
}

function stripMm(str) { return String(str || '').replace(/<\/?[a-z0-9_:#-]+>/gi, '').trim(); }

function prettyItemName(shortName) {
  if (!shortName) return 'Empty';
  return shortName.split('_').map(w => w ? w[0].toUpperCase() + w.slice(1) : '').join(' ');
}

function armorTierRgb(itemName) {
  if (!itemName) return null;
  if (itemName.startsWith('netherite_')) return [0.30, 0.27, 0.31];
  if (itemName.startsWith('diamond_'))   return [0.24, 0.87, 0.85];
  if (itemName.startsWith('iron_'))      return [0.84, 0.86, 0.89];
  if (itemName.startsWith('golden_'))    return [0.96, 0.82, 0.28];
  if (itemName.startsWith('chainmail_')) return [0.58, 0.61, 0.65];
  if (itemName.startsWith('leather_'))   return [0.62, 0.40, 0.25];
  if (itemName.startsWith('copper_'))    return [0.85, 0.49, 0.33];
  if (itemName.startsWith('turtle_'))    return [0.28, 0.68, 0.32];
  return [0.76, 0.78, 0.82];
}

function armorMaterialName(itemName) {
  if (!itemName) return null;
  if (itemName.startsWith('netherite_')) return 'netherite';
  if (itemName.startsWith('diamond_'))   return 'diamond';
  if (itemName.startsWith('iron_'))      return 'iron';
  if (itemName.startsWith('golden_'))    return 'gold';
  if (itemName.startsWith('chainmail_')) return 'chainmail';
  if (itemName.startsWith('leather_'))   return 'leather';
  if (itemName.startsWith('copper_'))    return 'copper';
  if (itemName.startsWith('turtle_'))    return 'turtle_scute';
  return null;
}

function itemHoldKind(itemName) {
  if (!itemName) return 'none';
  if (itemName === 'shield') return 'shield';
  if (itemName === 'bow') return 'bow';
  if (itemName === 'crossbow') return 'crossbow';
  if (
    itemName.endsWith('_sword') ||
    itemName.endsWith('_axe') ||
    itemName.endsWith('_pickaxe') ||
    itemName.endsWith('_shovel') ||
    itemName.endsWith('_hoe') ||
    itemName === 'trident' ||
    itemName === 'mace' ||
    itemName === 'fishing_rod'
  ) {
    return 'handheld';
  }
  return 'item';
}

// --- WebGL 2 Shaders ---
const TERRAIN_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec2 aUv;
layout(location = 2) in vec4 aColor;
uniform mat4 uViewProj;
uniform vec3 uCamPos;
centroid out vec2 vUv;
out vec4 vColor;
out float vDist;
void main() {
  vUv = aUv;
  vColor = aColor;
  vDist = length(aPos - uCamPos);
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`;

const TERRAIN_FS = `#version 300 es
precision highp float;
centroid in vec2 vUv;
in vec4 vColor;
in float vDist;
uniform sampler2D uAtlas;
uniform vec3 uFogColor;
uniform vec3 uAmbientTint;
uniform float uFogStart;
uniform float uFogEnd;
uniform int uCutout;
out vec4 outColor;
void main() {
  vec4 tex = texture(uAtlas, vUv);
  if (uCutout == 1 && tex.a < 0.45) discard;
  vec3 rgb = tex.rgb * vColor.rgb * uAmbientTint;
  float alpha = tex.a * vColor.a;
  float fog = clamp((vDist - uFogStart) / (uFogEnd - uFogStart), 0.0, 1.0);
  rgb = mix(rgb, uFogColor, fog * 0.78);
  outColor = vec4(rgb, alpha);
}`;

const SOLID_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec4 aColor;
uniform mat4 uViewProj;
out vec4 vColor;
void main() {
  vColor = aColor;
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`;

const SOLID_FS = `#version 300 es
precision highp float;
in vec4 vColor;
out vec4 outColor;
void main() {
  outColor = vColor;
}`;

// Textured 3D entity shader (skins & 3D held item sprites)
const ENT_TEX_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec2 aUv;
layout(location = 2) in float aShade;
uniform mat4 uViewProj;
out vec2 vUv;
out float vShade;
void main() {
  vUv = aUv;
  vShade = aShade;
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`;

const ENT_TEX_FS = `#version 300 es
precision highp float;
in vec2 vUv;
in float vShade;
uniform sampler2D uTex;
uniform float uAlpha;
uniform vec4 uFlash;
out vec4 outColor;
void main() {
  vec4 tex = texture(uTex, vUv);
  if (tex.a < 0.25) discard;
  vec3 col = mix(tex.rgb * vShade, uFlash.rgb, uFlash.a);
  outColor = vec4(col, tex.a * uAlpha);
}`;

function compileShader(gl, type, src) {
  const s = gl.createShader(type);
  gl.shaderSource(s, src);
  gl.compileShader(s);
  if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
  return s;
}

function createProgram(gl, vs, fs) {
  const p = gl.createProgram();
  gl.attachShader(p, compileShader(gl, gl.VERTEX_SHADER, vs));
  gl.attachShader(p, compileShader(gl, gl.FRAGMENT_SHADER, fs));
  gl.linkProgram(p);
  if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(p));
  return p;
}

function makeNearestTex(gl, source, w = 0, h = 0) {
  const tex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
  if (source instanceof Uint8Array) {
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, source);
  } else {
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
  }
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  return tex;
}

// Minecraft-grade 4-level per-tile mipmapped atlas texture + anisotropic filtering.
// Each 16x16 tile downsamples strictly inside its own tile boundary (levels 0..4 = 16 -> 8 -> 4 -> 2 -> 1),
// eliminating distant sand/water moire gridlines while keeping crisp pixel-art up close and zero cross-tile bleed!
function makeAtlasTex(gl, source, w = 256, h = 128) {
  let pixels;
  if (source instanceof Uint8Array) {
    pixels = source;
  } else {
    w = source.width || w;
    h = source.height || h;
    const c = document.createElement('canvas');
    c.width = w;
    c.height = h;
    const ctx = c.getContext('2d');
    ctx.drawImage(source, 0, 0, w, h);
    pixels = new Uint8Array(ctx.getImageData(0, 0, w, h).data.buffer);
  }

  const tex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);

  let cur = pixels;
  let cw = w, ch = h;
  const maxLevel = 4; // 16x16 tile -> 1x1 tile; never blends across neighbor tiles!
  for (let lvl = 1; lvl <= maxLevel; lvl++) {
    const nw = cw >> 1, nh = ch >> 1;
    const next = new Uint8Array(nw * nh * 4);
    for (let y = 0; y < nh; y++) {
      for (let x = 0; x < nw; x++) {
        let r = 0, g = 0, b = 0, aSum = 0, wSum = 0;
        for (let dy = 0; dy < 2; dy++) {
          for (let dx = 0; dx < 2; dx++) {
            const o = ((y * 2 + dy) * cw + (x * 2 + dx)) * 4;
            const a = cur[o + 3];
            aSum += a;
            if (a > 0) {
              r += cur[o] * a;
              g += cur[o + 1] * a;
              b += cur[o + 2] * a;
              wSum += a;
            }
          }
        }
        const dst = (y * nw + x) * 4;
        if (wSum > 0) {
          next[dst] = Math.round(r / wSum);
          next[dst + 1] = Math.round(g / wSum);
          next[dst + 2] = Math.round(b / wSum);
        }
        next[dst + 3] = Math.round(aSum * 0.25);
      }
    }
    gl.texImage2D(gl.TEXTURE_2D, lvl, gl.RGBA, nw, nh, 0, gl.RGBA, gl.UNSIGNED_BYTE, next);
    cur = next;
    cw = nw;
    ch = nh;
  }

  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_BASE_LEVEL, 0);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAX_LEVEL, maxLevel);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST_MIPMAP_LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  return tex;
}

// --- DOM Elements ---
const glCanvas = document.getElementById('glCanvas');
const overlayCanvas = document.getElementById('overlayCanvas');
const octx = overlayCanvas.getContext('2d');
const stageEl = document.getElementById('stage');
const statusToast = document.getElementById('statusToast');
const roundBadge = document.getElementById('roundBadge');
const texBadge = document.getElementById('texBadge');
const texBadgeText = document.getElementById('texBadgeText');
const feedPanel = document.getElementById('feedPanel');
const feedList = document.getElementById('feedList');
const feedFilters = document.getElementById('feedFilters');
const feedJump = document.getElementById('feedJump');
const sidebarEl = document.getElementById('sidebar');
const rosterList = document.getElementById('rosterList');
const detailBody = document.getElementById('detailBody');
const aliveCountEl = document.getElementById('aliveCount');
const totalCountEl = document.getElementById('totalCount');
const eventCountEl = document.getElementById('eventCount');
const scrubber = document.getElementById('scrubber');
const deathMarkersEl = document.getElementById('deathMarkers');
const timeNowEl = document.getElementById('timeNow');
const timeTotalEl = document.getElementById('timeTotal');
const perfStatsEl = document.getElementById('perfStats');
const ycutSlider = document.getElementById('ycutSlider');
const ycutValue = document.getElementById('ycutValue');
const btnDemoOverworld = document.getElementById('btnDemoOverworld');
const btnDemoNether = document.getElementById('btnDemoNether');
const btnDemoLive20 = document.getElementById('btnDemoLive20');
const btnPlay = document.getElementById('btnPlay');
const loopBtn = document.getElementById('loopBtn');
const btnOrbitMode = document.getElementById('btnOrbitMode');
const btnFlyMode = document.getElementById('btnFlyMode');
const btnPovMode = document.getElementById('btnPovMode');
const btnViewMode = document.getElementById('btnViewMode');
const btnMobs = document.getElementById('btnMobs');
const btnTrails = document.getElementById('btnTrails');
const btnBorder = document.getElementById('btnBorder');
const btnToggleMinimap = document.getElementById('btnToggleMinimap');
const btnHideMinimap = document.getElementById('btnHideMinimap');
const btnHideLedger = document.getElementById('btnHideLedger');
const minimapCard = document.getElementById('minimapCard');
const povHealthHud = document.getElementById('povHealthHud');
const povHealthHead = document.getElementById('povHealthHead');
const povHealthName = document.getElementById('povHealthName');
const povHealthNum = document.getElementById('povHealthNum');
const povHealthHearts = document.getElementById('povHealthHearts');
const povHctx = povHealthHearts?.getContext('2d') || null;
const recentSelect = document.getElementById('recentSelect');
const pveHudCard = document.getElementById('pveHudCard');
const pveHudHead = document.getElementById('pveHudHead');
const pveHudStructure = document.getElementById('pveHudStructure');
const pveHudVariant = document.getElementById('pveHudVariant');
const pveHudResult = document.getElementById('pveHudResult');
const pveHudPlayer = document.getElementById('pveHudPlayer');
const pveHudTime = document.getElementById('pveHudTime');
const pveHudScore = document.getElementById('pveHudScore');
const pveHudGoal = document.getElementById('pveHudGoal');
const pveHudMobs = document.getElementById('pveHudMobs');
const pveStatLbl1 = document.getElementById('pveStatLbl1');
const pveStatLbl2 = document.getElementById('pveStatLbl2');
const pveStatLbl3 = document.getElementById('pveStatLbl3');
const pveStatLbl4 = document.getElementById('pveStatLbl4');
const btnAutoCut = document.getElementById('btnAutoCut');
const btnCardPov = document.getElementById('btnCardPov');
const minimapCanvas = document.getElementById('minimapCanvas');
const mctx = minimapCanvas.getContext('2d');
const minimapCompass = document.getElementById('minimapCompass');
const minimapCoords = document.getElementById('minimapCoords');
const controlsLedger = document.getElementById('controlsLedger');
const ledgerModeBadge = document.getElementById('ledgerModeBadge');
const btnControlsToggle = document.getElementById('btnControlsToggle');
const toastEl = document.getElementById('toast');
const loadoutCard = document.getElementById('loadoutCard');
const loadoutFace = document.getElementById('loadoutFace');
const loadoutName = document.getElementById('loadoutName');
const loadoutHp = document.getElementById('loadoutHp');
const loadoutSlots = document.getElementById('loadoutSlots');
const teamsSection = document.getElementById('teamsSection');
const dimSep = document.getElementById('dimSep');
const dimSwitcher = document.getElementById('dimSwitcher');
const dimButtons = [
  document.getElementById('btnDim0'),
  document.getElementById('btnDim1'),
  document.getElementById('btnDim2'),
];

const gl = glCanvas.getContext('webgl2', { antialias: true, alpha: false });
if (!gl) {
  statusToast.textContent = 'WebGL 2 is required for the 3D replay viewer.';
  throw new Error('No WebGL 2');
}

const terrainProg = createProgram(gl, TERRAIN_VS, TERRAIN_FS);
const solidProg = createProgram(gl, SOLID_VS, SOLID_FS);
const entTexProg = createProgram(gl, ENT_TEX_VS, ENT_TEX_FS);

const uTerrain = {
  vp: gl.getUniformLocation(terrainProg, 'uViewProj'),
  cam: gl.getUniformLocation(terrainProg, 'uCamPos'),
  atlas: gl.getUniformLocation(terrainProg, 'uAtlas'),
  fogColor: gl.getUniformLocation(terrainProg, 'uFogColor'),
  ambientTint: gl.getUniformLocation(terrainProg, 'uAmbientTint'),
  fogStart: gl.getUniformLocation(terrainProg, 'uFogStart'),
  fogEnd: gl.getUniformLocation(terrainProg, 'uFogEnd'),
  cutout: gl.getUniformLocation(terrainProg, 'uCutout'),
};
const uSolid = { vp: gl.getUniformLocation(solidProg, 'uViewProj') };
const uEntTex = {
  vp: gl.getUniformLocation(entTexProg, 'uViewProj'),
  tex: gl.getUniformLocation(entTexProg, 'uTex'),
  alpha: gl.getUniformLocation(entTexProg, 'uAlpha'),
  flash: gl.getUniformLocation(entTexProg, 'uFlash'),
};

// Dynamic solid VBO (armor, trails, border, death beams): [x,y,z, r,g,b,a] = 28 B
const dynVao = gl.createVertexArray();
const dynVbo = gl.createBuffer();
gl.bindVertexArray(dynVao);
gl.bindBuffer(gl.ARRAY_BUFFER, dynVbo);
gl.enableVertexAttribArray(0);
gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 28, 0);
gl.enableVertexAttribArray(1);
gl.vertexAttribPointer(1, 4, gl.FLOAT, false, 28, 12);
gl.bindVertexArray(null);

// Dynamic textured-entity VBO (skins & held items): [x,y,z, u,v, shade] = 24 B
const entVao = gl.createVertexArray();
const entVbo = gl.createBuffer();
gl.bindVertexArray(entVao);
gl.bindBuffer(gl.ARRAY_BUFFER, entVbo);
gl.enableVertexAttribArray(0);
gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 24, 0);
gl.enableVertexAttribArray(1);
gl.vertexAttribPointer(1, 2, gl.FLOAT, false, 24, 12);
gl.enableVertexAttribArray(2);
gl.vertexAttribPointer(2, 1, gl.FLOAT, false, 24, 20);
gl.bindVertexArray(null);

const texPack = new MojangTexturePack();
let wasm = null;
let baseAtlasRgba = null;
let atlasTex = null;
let meta = null;
const sectionMeshes = new Map();

// Skin, Armor & Item texture caches
const skinStore = new Map();     // username -> { tex, img, w, h, status }
const itemGlTex = new Map();     // shortName -> WebGLTexture | null
const itemUrls = new Map();      // shortName -> objectURL | null
const itemRequested = new Set();
const armorGlTex = new Map();    // "mat:layer" -> WebGLTexture | null
const armorRequested = new Set();
const mobGlTex = new Map();      // relPath -> { tex, w, h } | null
const mobRequested = new Set();

// Animated Minecraft fire textures (block/fire_0.png & block/fire_1.png) with CC0 flame fallback
let fireTex0 = null;
let fireTex1 = null;
let fireTex0Frames = 1;
let fireTex1Frames = 1;

function makeFallbackFireTex(gl) {
  const px = new Uint8Array(16 * 16 * 4);
  for (let y = 0; y < 16; y++) {
    for (let x = 0; x < 16; x++) {
      const dx = Math.abs(x - 7.5);
      const wave = ((x * 5 + y * 3) % 4) * 0.4;
      const maxD = (y * 0.48) + 1.2 - wave;
      const idx = (y * 16 + x) * 4;
      if (y >= 2 && dx <= maxD) {
        if (dx <= 2.0 && y >= 9) {
          px[idx] = 255; px[idx + 1] = 244; px[idx + 2] = 148; px[idx + 3] = 255;
        } else if (dx <= 4.2 && y >= 5) {
          px[idx] = 255; px[idx + 1] = 158; px[idx + 2] = 36; px[idx + 3] = 255;
        } else {
          px[idx] = 232; px[idx + 1] = 74; px[idx + 2] = 22; px[idx + 3] = 245;
        }
      }
    }
  }
  return makeNearestTex(gl, px, 16, 16);
}

const fallbackFireTex = makeFallbackFireTex(gl);

function pushFireQuad(out, p0, p1, p2, p3, vTop, vBot) {
  // Double-sided (drawn with CULL_FACE disabled): bottom=(p0,p1), top=(p2,p3)
  out.push(
    p0[0], p0[1], p0[2], 0.01, vBot, 1.0,
    p1[0], p1[1], p1[2], 0.99, vBot, 1.0,
    p2[0], p2[1], p2[2], 0.99, vTop, 1.0,
    p0[0], p0[1], p0[2], 0.01, vBot, 1.0,
    p2[0], p2[1], p2[2], 0.99, vTop, 1.0,
    p3[0], p3[1], p3[2], 0.01, vTop, 1.0,
  );
}

function pushEntityFire(f0Out, f1Out, bx, by, bz, halfW, height, animTick) {
  const f0 = animTick % fireTex0Frames;
  const f1 = (animTick + 7) % fireTex1Frames;
  const v0Top = (f0 + 0.02) / fireTex0Frames;
  const v0Bot = (f0 + 0.98) / fireTex0Frames;
  const v1Top = (f1 + 0.02) / fireTex1Frames;
  const v1Bot = (f1 + 0.98) / fireTex1Frames;
  const topW = halfW * 0.72;
  const y0 = by;
  const y1 = by + height;

  // Front (+Z) & Back (-Z) flames using fire_0
  pushFireQuad(
    f0Out,
    [bx - halfW, y0, bz + halfW], [bx + halfW, y0, bz + halfW],
    [bx + topW,  y1, bz + topW],  [bx - topW,  y1, bz + topW],
    v0Top, v0Bot
  );
  pushFireQuad(
    f0Out,
    [bx + halfW, y0, bz - halfW], [bx - halfW, y0, bz - halfW],
    [bx - topW,  y1, bz - topW],  [bx + topW,  y1, bz - topW],
    v0Top, v0Bot
  );
  // Right (+X) & Left (-X) flames using fire_1
  pushFireQuad(
    f1Out,
    [bx + halfW, y0, bz + halfW], [bx + halfW, y0, bz - halfW],
    [bx + topW,  y1, bz - topW],  [bx + topW,  y1, bz + topW],
    v1Top, v1Bot
  );
  pushFireQuad(
    f1Out,
    [bx - halfW, y0, bz - halfW], [bx - halfW, y0, bz + halfW],
    [bx - topW,  y1, bz + topW],  [bx - topW,  y1, bz - topW],
    v1Top, v1Bot
  );
  // Inner crossed flames for top-down / steep camera angles
  const inW = halfW * 0.92;
  const inY1 = by + height * 0.90;
  pushFireQuad(
    f0Out,
    [bx - inW, y0, bz - inW], [bx + inW, y0, bz + inW],
    [bx + inW, inY1, bz + inW], [bx - inW, inY1, bz - inW],
    v0Top, v0Bot
  );
  pushFireQuad(
    f1Out,
    [bx + inW, y0, bz - inW], [bx - inW, y0, bz + inW],
    [bx - inW, inY1, bz + inW], [bx + inW, inY1, bz - inW],
    v1Top, v1Bot
  );
}

function requestMobTexture(relPath) {
  if (!relPath || !texPack.ready || mobRequested.has(relPath)) return;
  mobRequested.add(relPath);
  texPack.getEntityTexture(relPath).then(rec => {
    if (!rec) { mobGlTex.set(relPath, null); return; }
    const tex = makeNearestTex(gl, rec.bitmap);
    mobGlTex.set(relPath, { tex, w: rec.w, h: rec.h });
  }).catch(() => { mobGlTex.set(relPath, null); });
}
let heartSprites = null;         // { container, full, half, absorbingFull, absorbingHalf }
let borderTex = null;            // Mojang 26.3 misc/forcefield.png (REPEAT wrapped)

const state = {
  playing: false,
  loop: false,
  stopTick: 0,
  speed: 1.0,
  tick: 0,
  lastSeekTick: -1,
  showMobs: true,
  showTrails: true,
  showBorder: true,
  topDown: false,
  camMode: 'orbit',       // 'orbit' | 'fly' | 'pov'
  autoCut: false,         // Corte Y stays Full by default unless user toggles Auto (C)
  showMinimap: true,
  surfaceBaseY: 64,       // estimated surface Y from tick 0 player positions
  defaultCutY: 321,       // Full in Overworld/End; sliced below Y=127 bedrock roof in Nether
  lastAppliedCutY: 321,
  followSlot: null,
  camTarget: [0, 72, 0],
  camYaw: 0.65,
  camPitch: 0.58,
  camDist: 75,
  flyPos: [0, 82, 45],
  flySpeed: 16,           // blocks/sec (Scroll adjusts in Fly mode)
  keys: new Set(),
  lastLoadoutKey: '',
  lastProfileKey: '',
  lastTeamsKey: '',
  lastTeamsUpdateMs: 0,
  feedEvents: [],
  feedShownCount: 0,
  feedPinned: true,
  minimapTerrainCanvas: null,
  activeDim: 0,
  dimsMask: 1,
  lastEvictMs: 0,
};

function activeDimName() {
  if (state.dimsMask > 1) return DIM_NAMES[state.activeDim] || 'overworld';
  return meta?.dimension || 'overworld';
}

function updateDimSwitcherUi() {
  const multi = state.dimsMask > 1;
  if (dimSep) dimSep.hidden = !multi;
  if (dimSwitcher) dimSwitcher.hidden = !multi;
  for (let d = 0; d < 3; d++) {
    const btn = dimButtons[d];
    if (!btn) continue;
    btn.hidden = (state.dimsMask & (1 << d)) === 0;
    btn.classList.toggle('active', state.activeDim === d);
  }
}

function switchDimension(dim, skipMeshPump = false) {
  const target = Math.max(0, Math.min(2, Number(dim) || 0));
  if (target === state.activeDim && !skipMeshPump) return;
  state.activeDim = target;
  if (wasm && typeof wasm.set_dimension === 'function') {
    wasm.set_dimension(target);
  }
  clearAllSections();
  buildMinimapTerrain();
  updateDimSwitcherUi();
  if (meta) {
    state.lastAppliedCutY = meta.max_y + 1;
    if (ycutSlider) ycutSlider.value = String(meta.max_y + 1);
    if (ycutValue) ycutValue.textContent = 'Full';
  }
  if (!skipMeshPump) {
    pumpDirtyMeshes(256);
  }
}

for (let d = 0; d < 3; d++) {
  dimButtons[d]?.addEventListener('click', () => {
    switchDimension(d);
  });
}

function getDimensionTheme() {
  const dim = activeDimName();
  const largeWorld = (meta?.half_size || 0) > 256;
  if (dim === 'nether') {
    return {
      clear: [0.18, 0.045, 0.045],
      fog: [0.24, 0.06, 0.05],
      fogStart: 48.0,
      fogEnd: largeWorld ? 240.0 : 195.0,
      ambient: [1.08, 0.93, 0.89],
    };
  }
  if (dim === 'end') {
    return {
      clear: [0.06, 0.04, 0.10],
      fog: [0.09, 0.06, 0.14],
      fogStart: 85.0,
      fogEnd: largeWorld ? 340.0 : 280.0,
      ambient: [0.96, 0.92, 1.06],
    };
  }
  return {
    clear: [0.49, 0.69, 0.90],
    fog: [0.54, 0.72, 0.90],
    fogStart: largeWorld ? 185.0 : 130.0,
    fogEnd: largeWorld ? 480.0 : 360.0,
    ambient: [1.0, 1.0, 1.0],
  };
}

function applyCutY(y) {
  if (!wasm || !meta) return;
  const maxFull = meta.max_y + 1;
  const clamped = Math.max(meta.min_y, Math.min(maxFull, Math.round(y)));
  if (clamped === state.lastAppliedCutY) return;
  state.lastAppliedCutY = clamped;
  ycutSlider.value = String(clamped);
  ycutValue.textContent = clamped > meta.max_y ? 'Full' : `Y ${clamped}`;
  wasm.set_cut_y(clamped);
}

function getOrbitEye() {
  const cosP = Math.cos(state.camPitch);
  return [
    state.camTarget[0] + Math.sin(state.camYaw) * cosP * state.camDist,
    state.camTarget[1] + Math.sin(state.camPitch) * state.camDist,
    state.camTarget[2] + Math.cos(state.camYaw) * cosP * state.camDist,
  ];
}

function updateCamModeUi() {
  btnOrbitMode?.classList.toggle('active', state.camMode === 'orbit');
  btnFlyMode?.classList.toggle('active', state.camMode === 'fly');
  btnPovMode?.classList.toggle('active', state.camMode === 'pov');
  btnCardPov?.classList.toggle('active', state.camMode === 'pov');
  btnAutoCut?.classList.toggle('active', state.autoCut);
  btnYcutReset?.classList.toggle('active', !state.autoCut && (!meta || state.lastAppliedCutY > meta.max_y));
  if (ledgerModeBadge) {
    if (state.camMode === 'fly') ledgerModeBadge.textContent = `VUELO · ${state.flySpeed.toFixed(0)} b/s`;
    else if (state.camMode === 'pov') ledgerModeBadge.textContent = '1ª PERSONA';
    else ledgerModeBadge.textContent = 'ORBITAR';
  }
}

function setCamMode(mode) {
  if (mode === state.camMode) return;
  if (mode === 'fly') {
    // Preserve current camera eye position seamlessly
    if (state.camMode === 'orbit') {
      state.flyPos = getOrbitEye();
    }
    state.followSlot = null;
    state.topDown = false;
    state.camMode = 'fly';
    if (btnViewMode) { btnViewMode.textContent = '3D View'; btnViewMode.classList.remove('active'); }
    // Restore full ceiling in Spectator Fly inside Nether so the cavern roof & hanging glowstone appear overhead
    if (state.autoCut && meta?.dimension === 'nether') applyCutY(meta.max_y + 1);
    updateRosterHighlights();
  } else if (mode === 'pov') {
    if (state.followSlot === null && meta?.roster?.length) {
      state.followSlot = meta.roster[0].slot;
    }
    if (state.followSlot === null) return;
    state.camMode = 'pov';
    state.topDown = false;
    if (btnViewMode) { btnViewMode.textContent = '3D View'; btnViewMode.classList.remove('active'); }
    // Restore full ceiling in 1st-person POV so tunnels & Nether caverns look enclosed & authentic
    if (state.autoCut && meta) applyCutY(meta.max_y + 1);
    updateRosterHighlights();
  } else {
    if (state.camMode === 'fly') {
      const cosP = Math.cos(state.camPitch);
      const fx = -Math.sin(state.camYaw) * cosP;
      const fy = -Math.sin(state.camPitch);
      const fz = -Math.cos(state.camYaw) * cosP;
      state.camDist = 10;
      state.camTarget = [
        state.flyPos[0] + fx * state.camDist,
        state.flyPos[1] + fy * state.camDist,
        state.flyPos[2] + fz * state.camDist,
      ];
    }
    state.camMode = 'orbit';
    if (state.autoCut && meta?.dimension === 'nether') applyCutY(state.defaultCutY);
  }
  updateCamModeUi();
}

function setStatus(msg, autoHide = false) {
  statusToast.textContent = msg;
  statusToast.classList.remove('hidden');
  if (autoHide) setTimeout(() => statusToast.classList.add('hidden'), 2800);
}

// --- Real NameMC / Minecraft Skins loader ---
function drawSkinFaceToCanvas(canvas, img) {
  const ctx = canvas.getContext('2d');
  ctx.imageSmoothingEnabled = false;
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  if (!img) return;
  const sw = img.width, sh = img.height;
  // Base head face: (8,8)-(16,16) on 64px wide skin
  const s = sw / 64;
  ctx.drawImage(img, 8 * s, 8 * s, 8 * s, 8 * s, 0, 0, canvas.width, canvas.height);
  // Hat overlay: (40,8)-(48,16)
  if (sh >= 32 * s) {
    ctx.drawImage(img, 40 * s, 8 * s, 8 * s, 8 * s, 0, 0, canvas.width, canvas.height);
  }
}

function loadImageCors(url) {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.crossOrigin = 'anonymous';
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error(`Failed ${url}`));
    img.src = url;
  });
}

async function ensurePlayerSkin(username, slot) {
  if (!username || skinStore.has(username)) return;
  skinStore.set(username, { tex: null, img: null, w: 64, h: 64, status: 'loading' });
  const urls = [
    `https://mc-heads.net/skin/${encodeURIComponent(username)}`,
    `https://minotar.net/skin/${encodeURIComponent(username)}`,
  ];
  for (const url of urls) {
    try {
      const img = await loadImageCors(url);
      // Normalize legacy 64x32 skins onto a 64x64 canvas so left limb UVs work cleanly
      const c = document.createElement('canvas');
      c.width = 64;
      c.height = 64;
      const ctx = c.getContext('2d');
      ctx.imageSmoothingEnabled = false;
      ctx.drawImage(img, 0, 0, img.width, img.height, 0, 0, 64, img.height >= img.width ? 64 : 32);
      if (img.height < img.width) {
        // Mirror right arm/leg to left arm/leg slots on legacy 64x32 skins
        ctx.drawImage(c, 0, 16, 16, 16, 16, 48, 16, 16);
        ctx.drawImage(c, 40, 16, 16, 16, 32, 48, 16, 16);
      }
      const tex = makeNearestTex(gl, c);
      skinStore.set(username, { tex, img: c, w: 64, h: 64, status: 'ready' });
      const headCanvas = document.getElementById(`head-${slot}`);
      if (headCanvas) drawSkinFaceToCanvas(headCanvas, c);
      const teamHeadCanvas = document.getElementById(`thead-${slot}`);
      if (teamHeadCanvas) drawSkinFaceToCanvas(teamHeadCanvas, c);
      if (state.followSlot === slot) {
        drawSkinFaceToCanvas(loadoutFace, c);
        const phc = document.getElementById('profileHeadCanvas');
        if (phc) drawSkinFaceToCanvas(phc, c);
      }
      return;
    } catch {
      // try next CDN
    }
  }
  skinStore.set(username, { tex: null, img: null, w: 64, h: 64, status: 'failed' });
}

function requestItemTexture(shortName) {
  if (!shortName || !texPack.ready || itemRequested.has(shortName)) return Promise.resolve();
  itemRequested.add(shortName);
  return texPack.getItemTexture(shortName).then(rec => {
    if (!rec) {
      itemGlTex.set(shortName, null);
      itemUrls.set(shortName, null);
      return;
    }
    itemGlTex.set(shortName, makeNearestTex(gl, rec.bitmap));
    itemUrls.set(shortName, rec.url);
    state.lastLoadoutKey = ''; // refresh HUD icons
    state.lastProfileKey = ''; // refresh right-sidebar profile icons
    state.lastTeamsKey = '';   // refresh below-the-fold team loadout cards
  });
}

function requestArmorTexture(material, layer) {
  if (!material || !texPack.ready) return Promise.resolve();
  const key = `${material}:${layer}`;
  if (armorRequested.has(key)) return Promise.resolve();
  armorRequested.add(key);
  return texPack.getArmorTexture(material, layer).then(bmp => {
    if (!bmp) {
      armorGlTex.set(key, null);
      return;
    }
    armorGlTex.set(key, makeNearestTex(gl, bmp));
  });
}

function prefetchReplayItems() {
  if (!meta?.items || !texPack.ready) return Promise.resolve();
  const names = Object.values(meta.items).filter(Boolean);
  const jobs = [];
  for (const name of names) {
    const mat = armorMaterialName(name);
    if (mat) {
      if (name.endsWith('_leggings')) jobs.push(requestArmorTexture(mat, 'leggings'));
      else if (name.endsWith('_helmet') || name.endsWith('_chestplate') || name.endsWith('_boots')) {
        jobs.push(requestArmorTexture(mat, 'humanoid'));
      }
    }
    if (name === 'shield') jobs.push(requestArmorTexture('shield', 'shield'));
  }
  for (const name of names) {
    jobs.push(requestItemTexture(name));
  }
  return Promise.all(jobs);
}

// --- Section GPU upload ---
function destroySectionGpu(entry) {
  for (const k of ['opVao', 'trVao']) if (entry[k]) gl.deleteVertexArray(entry[k]);
  for (const k of ['opVbo', 'opIbo', 'trVbo', 'trIbo']) if (entry[k]) gl.deleteBuffer(entry[k]);
}

function clearAllSections() {
  for (const entry of sectionMeshes.values()) destroySectionGpu(entry);
  sectionMeshes.clear();
}

function uploadMeshPass(vertsF32, idxU32) {
  if (!idxU32.length) return { vao: null, vbo: null, ibo: null, count: 0 };
  const vao = gl.createVertexArray();
  const vbo = gl.createBuffer();
  const ibo = gl.createBuffer();
  gl.bindVertexArray(vao);
  gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
  gl.bufferData(gl.ARRAY_BUFFER, vertsF32, gl.STATIC_DRAW);
  gl.enableVertexAttribArray(0);
  gl.vertexAttribPointer(0, 3, gl.FLOAT, false, VERTEX_STRIDE, 0);
  gl.enableVertexAttribArray(1);
  gl.vertexAttribPointer(1, 2, gl.FLOAT, false, VERTEX_STRIDE, 12);
  gl.enableVertexAttribArray(2);
  gl.vertexAttribPointer(2, 4, gl.UNSIGNED_BYTE, true, VERTEX_STRIDE, 20);
  gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, ibo);
  gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, idxU32, gl.STATIC_DRAW);
  gl.bindVertexArray(null);
  return { vao, vbo, ibo, count: idxU32.length };
}

function currentCameraChunk() {
  const ox = meta?.origin_x || 0;
  const oz = meta?.origin_z || 0;
  const pos = state.camMode === 'fly' ? state.flyPos : state.camTarget;
  return [Math.floor((pos[0] + ox) / 16), Math.floor((pos[2] + oz) / 16)];
}

function evictFarSections(camCx, camCz, maxDist = 22) {
  if (!wasm || sectionMeshes.size === 0) return;
  const markDirty = typeof wasm.mark_chunk_dirty === 'function';
  const evictedChunks = new Set();
  for (const [key, entry] of sectionMeshes) {
    if (Math.max(Math.abs(entry.cx - camCx), Math.abs(entry.cz - camCz)) > maxDist) {
      destroySectionGpu(entry);
      sectionMeshes.delete(key);
      if (markDirty) evictedChunks.add(`${entry.cx},${entry.cz}`);
    }
  }
  for (const ck of evictedChunks) {
    const [cx, cz] = ck.split(',').map(Number);
    wasm.mark_chunk_dirty(cx, cz);
  }
}

function pumpDirtyMeshes(budget = 48) {
  if (!wasm) return 0;
  const isLargeWorld = (meta?.half_size || 0) > 256;
  let count = 0;
  if (isLargeWorld && typeof wasm.mesh_dirty_near === 'function') {
    const [camCx, camCz] = currentCameraChunk();
    count = wasm.mesh_dirty_near(camCx, camCz, 18, budget);
  } else {
    count = wasm.mesh_dirty(budget);
  }
  if (count === 0) return 0;

  const mem = wasm.memory.buffer;
  const descs = new Int32Array(mem, wasm.batch_descs_ptr(), count * DESC_INTS);
  const vBase = wasm.batch_verts_ptr();
  const iBase = wasm.batch_indices_ptr();

  for (let s = 0; s < count; s++) {
    const o = s * DESC_INTS;
    const cx = descs[o], sy = descs[o + 1], cz = descs[o + 2];
    const opVOff = descs[o + 3], opVLen = descs[o + 4];
    const opIOff = descs[o + 5], opILen = descs[o + 6];
    const trVOff = descs[o + 7], trVLen = descs[o + 8];
    const trIOff = descs[o + 9], trILen = descs[o + 10];
    const key = `${cx},${sy},${cz}`;

    const prev = sectionMeshes.get(key);
    if (prev) destroySectionGpu(prev);

    const opV = new Float32Array(mem, vBase + opVOff * 4, opVLen);
    const opI = new Uint32Array(mem, iBase + opIOff * 4, opILen);
    const trV = new Float32Array(mem, vBase + trVOff * 4, trVLen);
    const trI = new Uint32Array(mem, iBase + trIOff * 4, trILen);

    if (opILen === 0 && trILen === 0) {
      sectionMeshes.delete(key);
      continue;
    }
    const op = uploadMeshPass(opV, opI);
    const tr = uploadMeshPass(trV, trI);
    sectionMeshes.set(key, {
      cx, cz,
      opVao: op.vao, opVbo: op.vbo, opIbo: op.ibo, opCount: op.count,
      trVao: tr.vao, trVbo: tr.vbo, trIbo: tr.ibo, trCount: tr.count,
    });
  }
  return count;
}

async function loadReplayById(runId, updateUrl = false) {
  setStatus(`Cargando replay ${runId}…`);
  try {
    const r = await fetch(`${API_BASE}/run/${encodeURIComponent(runId)}.bcreplay`);
    if (!r.ok) {
      setStatus(`No se encontró el replay ${runId} (${r.status})`);
      return;
    }
    if (updateUrl) {
      const u = new URL(location.href);
      u.searchParams.set('id', runId);
      history.replaceState(null, '', u.toString());
    }
    if (recentSelect && [...recentSelect.options].some(o => o.value === runId)) {
      recentSelect.value = runId;
    }
    await loadReplayArrayBuffer(await r.arrayBuffer(), runId);
  } catch (err) {
    setStatus(`Error cargando replay: ${err.message}`);
  }
}

async function fetchRecentReplays() {
  if (!recentSelect) return [];
  try {
    const r = await fetch(`${API_BASE}/recent`);
    if (!r.ok) return [];
    const list = await r.json();
    if (!Array.isArray(list) || !list.length) return [];
    recentSelect.innerHTML = IS_UHC_VIEWER
      ? '<option value="">Partidas UHC recientes…</option>'
      : IS_MEETUPS_VIEWER
        ? '<option value="">Rondas Meetups recientes…</option>'
        : '<option value="">Runs PvE recientes…</option>';
    for (const item of list) {
      const opt = document.createElement('option');
      opt.value = item.run_id;
      if (IS_UHC_VIEWER || item.kind === 'uhc') {
        const icon = item.winner ? '🏆' : '⚔';
        const totalSec = Math.round((item.elapsed_ms || 0) / 1000);
        const mm = Math.floor(totalSec / 60);
        const ss = String(totalSec % 60).padStart(2, '0');
        const mode = item.team_mode || 'FFA';
        const who = item.winner || 'Sin ganador';
        opt.textContent = `${icon} ${who} · UHC ${mode} · ${item.players || 0}p · ${item.kills || 0} bajas (${mm}:${ss})`;
      } else if (IS_MEETUPS_VIEWER || item.kind === 'meetups') {
        const icon = item.winner ? '🏆' : '⚔';
        const totalSec = Math.round((item.elapsed_ms || 0) / 1000);
        const mm = Math.floor(totalSec / 60);
        const ss = String(totalSec % 60).padStart(2, '0');
        const kit = stripMm(item.kit_name || `Kit ${item.kit_id || ''}`).trim();
        const mode = (item.team_mode || 'FFA').toUpperCase();
        const who = item.winner || 'Sin ganador';
        opt.textContent = `${icon} ${who} · ${kit} · ${mode} · ${item.players || 0}p (${mm}:${ss})`;
      } else {
        const icon = item.won ? '🏆' : '☠';
        const sec = ((item.elapsed_ms || 0) / 1000).toFixed(1);
        opt.textContent = `${icon} ${item.player || '?'} · ${stripMm(item.structure_name || item.structure_id || 'PvE')} (${sec}s · ${item.score || 0} pts)`;
      }
      recentSelect.appendChild(opt);
    }
    return list;
  } catch {
    return [];
  }
}

async function loadReplayArrayBuffer(buf, label) {
  const bytes = new Uint8Array(buf);
  const ptr = wasm.alloc(bytes.length);
  new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
  const rc = wasm.load_replay(ptr, bytes.length);
  wasm.dealloc(ptr, bytes.length);
  if (rc !== 0) {
    setStatus(`Failed to decode ${label} (code ${rc})`);
    return;
  }

  const readMeta = () => {
    const mPtr = wasm.meta_json_ptr();
    const mLen = wasm.meta_json_len();
    const mStr = new TextDecoder().decode(new Uint8Array(wasm.memory.buffer, mPtr, mLen));
    return JSON.parse(mStr);
  };
  meta = readMeta();

  // If this replay references an external deduplicated .bcarena, fetch & load it once!
  if (!meta.has_arena && meta.arena_sha256 && !/^0+$/.test(meta.arena_sha256)) {
    const sha = meta.arena_sha256;
    setStatus(`Cargando estructura 3D (${sha.slice(0, 8)})…`);
    try {
      let arenaBuf = arenaBufferCache.get(sha);
      if (!arenaBuf) {
        const ar = await fetch(`${API_BASE}/arena/${sha}.bcarena`);
        if (ar.ok) {
          arenaBuf = await ar.arrayBuffer();
          arenaBufferCache.set(sha, arenaBuf);
        }
      }
      if (arenaBuf) {
        const ab = new Uint8Array(arenaBuf);
        const aPtr = wasm.alloc(ab.length);
        new Uint8Array(wasm.memory.buffer, aPtr, ab.length).set(ab);
        const arc = wasm.load_arena(aPtr, ab.length);
        wasm.dealloc(aPtr, ab.length);
        if (arc === 0) {
          meta = readMeta();
        }
      }
    } catch (err) {
      console.warn('External arena fetch failed:', err);
    }
  }

  clearAllSections();
  state.tick = 0;
  state.lastSeekTick = -1;
  state.followSlot = null;
  state.playing = true;
  state.lastLoadoutKey = '';
  state.lastProfileKey = '';
  state.lastTeamsKey = '';
  btnPlay.textContent = '⏸';

  state.dimsMask = typeof wasm.dimensions_mask === 'function'
    ? wasm.dimensions_mask()
    : (meta.dimensions_mask || 1);
  state.activeDim = typeof wasm.active_dimension === 'function' ? wasm.active_dimension() : 0;
  updateDimSwitcherUi();

  const pm = meta.pve_meta || {};
  const isUhc = meta.mode === 'uhc' || pm.kind === 'uhc';
  const isMeetups = !isUhc && (meta.mode === 'meetups' || pm.kind === 'meetups');
  const isPve = !isUhc && !isMeetups && (meta.mode === 'pve' || Boolean(pm.structure_id));
  const dimTag = state.dimsMask > 1
    ? `${(meta.dimensions || []).map(d => d === 'overworld' ? 'OW' : d.toUpperCase()).join('+')} · `
    : meta.dimension === 'nether' ? 'NETHER · ' : meta.dimension === 'end' ? 'END · ' : '';
  const isLive20 = meta.mode === 'live20' || meta.round_id.startsWith('live20');
  const modeLabel = isUhc
    ? `UHC · ${pm.team_mode || 'FFA'}`
    : isPve
      ? `PvE · ${stripMm(pm.structure_name || pm.structure_id || 'Estructura')}`
      : isMeetups
        ? `Meetups · ${stripMm(pm.kit_name || 'Ronda')}`
        : isLive20 ? 'Bot Test 20p' : meta.dimension === 'nether' ? 'Nether 26.3' : 'Overworld 26.3';
  roundBadge.textContent = isPve
    ? `${dimTag}${modeLabel} · ${meta.mob_count || 0} mobs · ${meta.delta_count.toLocaleString()} deltas`
    : `${dimTag}${modeLabel} · ${meta.roster.length} jugadores · ${meta.delta_count.toLocaleString()} deltas`;
  if (isPve) {
    state.showBorder = false;
    btnBorder?.classList.remove('active');
    if (pveHudCard) {
      pveHudCard.hidden = false;
      if (pveStatLbl1) pveStatLbl1.textContent = 'Tiempo';
      if (pveStatLbl2) pveStatLbl2.textContent = 'Puntos';
      if (pveStatLbl3) pveStatLbl3.textContent = 'Objetivo';
      if (pveStatLbl4) pveStatLbl4.textContent = 'Mobs';
      const runnerName = pm.player || meta.roster?.[0]?.name || 'Jugador';
      if (pveHudHead) pveHudHead.src = `https://minotar.net/helm/${encodeURIComponent(runnerName)}/32.png`;
      if (pveHudStructure) pveHudStructure.textContent = stripMm(pm.structure_name || pm.structure_id || 'PvE');
      if (pveHudVariant) pveHudVariant.textContent = pm.layout ? `#${pm.layout}` : 'PvE';
      if (pveHudPlayer) pveHudPlayer.textContent = runnerName;
      if (pveHudResult) {
        pveHudResult.classList.remove('loss', 'practice');
        if (pm.practice) {
          pveHudResult.textContent = 'PRÁCTICA';
          pveHudResult.classList.add('practice');
        } else if (pm.won || pm.result === 'won') {
          pveHudResult.textContent = '🏆 COMPLETADO';
        } else {
          pveHudResult.textContent = pm.result === 'death' ? '☠ DERROTA' : 'FINALIZADO';
          pveHudResult.classList.add('loss');
        }
      }
      if (pveHudScore) {
        const sc = Number(pm.score || pm.completo_score || pm.rapid_score || 0);
        pveHudScore.textContent = `${sc.toLocaleString()} pts`;
      }
      if (pveHudGoal) {
        if (pm.gold_total > 0) pveHudGoal.textContent = `Oro ${pm.gold_mined || 0}/${pm.gold_total}`;
        else if (pm.chests_total > 0) pveHudGoal.textContent = `Cofres ${pm.chests_opened || 0}/${pm.chests_total}`;
        else pveHudGoal.textContent = `${meta.markers?.length || 0} hitos`;
      }
    }
  } else if (isMeetups || isUhc) {
    state.showBorder = true;
    btnBorder?.classList.add('active');
    if (pveHudCard) {
      pveHudCard.hidden = false;
      if (pveStatLbl1) pveStatLbl1.textContent = 'Tiempo';
      if (pveStatLbl2) pveStatLbl2.textContent = 'Vivos';
      if (pveStatLbl3) pveStatLbl3.textContent = 'Bajas';
      if (pveStatLbl4) pveStatLbl4.textContent = 'Borde';
      const winnerRaw = (pm.winner || '').trim();
      const firstWinner = (Array.isArray(pm.winner_members) && pm.winner_members[0])
        || winnerRaw.split(/[,+&/]/)[0].trim()
        || meta.roster?.[0]?.name
        || 'Jugador';
      if (pveHudHead) pveHudHead.src = `https://minotar.net/helm/${encodeURIComponent(firstWinner)}/32.png`;
      if (pveHudStructure) {
        pveHudStructure.textContent = isUhc
          ? `UHC · ${pm.team_mode || 'FFA'}`
          : stripMm(pm.kit_name || 'Meetups 24/7');
      }
      if (pveHudVariant) {
        if (isUhc) {
          const halfM = Math.round((pm.world_size || (meta.half_size * 2)) / 2);
          pveHudVariant.textContent = `Cap ${pm.chapters || 1} · ±${halfM}m`;
        } else {
          const tm = (pm.team_mode || 'FFA').toUpperCase();
          pveHudVariant.textContent = pm.round_index ? `R#${pm.round_index} · ${tm}` : tm;
        }
      }
      if (pveHudPlayer) {
        const scens = Array.isArray(pm.scenarios) && pm.scenarios.length ? pm.scenarios.join(', ') : 'Vanilla+';
        const iron = isUhc && pm.ironman ? ` · Ironman: ${pm.ironman}` : '';
        pveHudPlayer.textContent = winnerRaw ? `Ganador: ${winnerRaw} · ${scens}${iron}` : `${scens}${iron}`;
      }
      if (pveHudResult) {
        pveHudResult.classList.remove('loss', 'practice');
        if (winnerRaw) {
          pveHudResult.textContent = '🏆 VICTORIA';
        } else {
          pveHudResult.textContent = pm.result === 'reset' ? 'RESET' : pm.result === 'stopped' ? 'DETENIDO' : 'FINALIZADA';
          pveHudResult.classList.add('practice');
        }
      }
      if (pveHudScore) pveHudScore.textContent = `${meta.roster.length}/${meta.roster.length}`;
      if (pveHudGoal) pveHudGoal.textContent = String(pm.kills ?? (meta.deaths?.length || 0));
      if (pveHudMobs) pveHudMobs.textContent = pm.border_start ? `±${Math.round(pm.border_start / 2)}m` : `±${meta.half_size}m`;
    }
  } else if (pveHudCard) {
    pveHudCard.hidden = true;
  }
  btnDemoOverworld?.classList.toggle('active', meta.dimension !== 'nether' && !isLive20);
  btnDemoNether?.classList.toggle('active', meta.dimension === 'nether');
  btnDemoLive20?.classList.toggle('active', isLive20);
  buildMinimapTerrain();
  scrubber.max = String(Math.max(1, meta.duration_ticks));
  scrubber.value = '0';
  timeTotalEl.textContent = fmtTicks(meta.duration_ticks);

  // Stop cleanly once death or victory happens instead of looping.
  let endTick = meta.duration_ticks;
  if (isPve) {
    const termKinds = new Set(['death', 'won', 'timeout', 'escaped', 'abandoned']);
    const termMarkers = (meta.markers || []).filter(m => termKinds.has(m.kind));
    if (termMarkers.length > 0) {
      endTick = Math.min(meta.duration_ticks, termMarkers[termMarkers.length - 1].tick + 10);
    } else if (meta.deaths && meta.deaths.length > 0) {
      endTick = Math.min(meta.duration_ticks, meta.deaths[0].tick + 10);
    } else {
      const winMk = (meta.markers || []).find(m => m.kind === 'win');
      if (winMk) endTick = Math.min(meta.duration_ticks, winMk.tick + 10);
    }
  } else if (isMeetups || isUhc) {
    const winMk = (meta.markers || []).find(m => m.kind === 'win');
    if (winMk) endTick = Math.min(meta.duration_ticks, winMk.tick + (isUhc ? 40 : 30));
  }
  state.stopTick = Math.max(1, endTick);

  ycutSlider.min = String(meta.min_y);
  ycutSlider.max = String(meta.max_y + 1);
  state.lastAppliedCutY = meta.max_y + 1;

  state.camMode = 'orbit';
  state.camTarget = [0, (meta.min_y + meta.max_y) * 0.5 + 10, 0];
  state.camDist = (isUhc || meta.half_size > 256)
    ? Math.min(140, Math.max(55, meta.half_size * 0.14))
    : Math.max(45, meta.half_size * 1.15);
  state.camPitch = 0.58;
  state.camYaw = 0.65;

  const pCount = wasm.sample_poses(0);
  if (pCount > 0) {
    const pArr = new Float32Array(wasm.memory.buffer, wasm.poses_ptr(), pCount * POSE_FLOATS);
    let sx = 0, sy = 0, sz = 0, cnt = 0;
    for (let i = 0; i < pCount; i++) {
      const o = i * POSE_FLOATS;
      const pDim = (Math.round(pArr[o + 6]) & FLAG_DIM_MASK) >> FLAG_DIM_SHIFT;
      if (state.dimsMask > 1 && pDim !== state.activeDim) continue;
      sx += pArr[o + 1];
      sy += pArr[o + 2];
      sz += pArr[o + 3];
      cnt++;
    }
    if (cnt > 0) {
      if (isUhc || meta.half_size > 256) {
        state.camTarget[0] = sx / cnt;
        state.camTarget[2] = sz / cnt;
      }
      state.camTarget[1] = sy / cnt;
      state.surfaceBaseY = sy / cnt;
    }
  }

  // In the Nether, slice below the bedrock ceiling & upper overhang by default in Orbit mode so the glowing
  // lava ocean & forests open up immediately (Fly Cam / 1st POV automatically restore the full ceiling!).
  // Always keep Corte Y Full by default (user can click Auto or drag Corte Y anytime)
  state.defaultCutY = meta.max_y + 1;
  ycutSlider.value = String(state.defaultCutY);
  ycutValue.textContent = 'Full';
  const btnScrollTeams = document.getElementById('btnScrollTeams');
  if (btnScrollTeams) btnScrollTeams.hidden = (meta.mode === 'pve' || meta.roster.length <= 1);

  renderRosterAndFeed();
  for (const r of meta.roster) ensurePlayerSkin(r.name, r.slot);
  prefetchReplayItems();

  const q = new URLSearchParams(location.search);
  const startTick = Number(q.get('tick'));
  if (Number.isFinite(startTick) && startTick > 0) {
    state.tick = Math.min(meta.duration_ticks, startTick);
    scrubber.value = String(Math.floor(state.tick));
    if (q.get('pause') === '1') {
      state.playing = false;
      btnPlay.textContent = '▶';
    }
  }
  const qFollow = q.get('follow');
  if (qFollow === null && (meta.mode === 'pve' || meta.roster.length === 1) && meta.roster.length > 0) {
    state.followSlot = meta.roster[0].slot;
    state.camDist = 17.5;
    state.camPitch = 0.44;
    state.camYaw = 0.65;
    updateRosterHighlights();
  }
  if (qFollow !== null && Number.isFinite(Number(qFollow))) {
    state.followSlot = Number(qFollow);
    state.camDist = Number(q.get('dist')) || 10.5;
    state.camPitch = q.has('pitch') && Number.isFinite(Number(q.get('pitch'))) ? Number(q.get('pitch')) : 0.30;
    state.camYaw = q.has('yaw') && Number.isFinite(Number(q.get('yaw'))) ? Number(q.get('yaw')) : 0.55;
    updateRosterHighlights();
  }
  if (q.has('yaw') && Number.isFinite(Number(q.get('yaw')))) state.camYaw = Number(q.get('yaw'));
  if (q.has('pitch') && Number.isFinite(Number(q.get('pitch')))) state.camPitch = Number(q.get('pitch'));
  if (q.has('dist') && Number.isFinite(Number(q.get('dist')))) state.camDist = Number(q.get('dist'));
  if (q.get('autocut') === '0') state.autoCut = false;
  const qCutY = q.get('cutY');
  if (qCutY !== null && Number.isFinite(Number(qCutY))) {
    state.autoCut = false;
    applyCutY(Number(qCutY));
  }
  const qMode = q.get('mode');
  if (qMode === 'fly' || qMode === 'pov') {
    setCamMode(qMode);
    if (qMode === 'fly' && q.has('flyX') && q.has('flyY') && q.has('flyZ')) {
      state.flyPos = [Number(q.get('flyX')), Number(q.get('flyY')), Number(q.get('flyZ'))];
    }
  } else {
    updateCamModeUi();
  }

  wasm.seek_tick(Math.floor(state.tick));
  pumpDirtyMeshes(512);
  setStatus(`Loaded ${meta.round_id} (${meta.roster.length} players, ${meta.delta_count} deltas)`, true);
  if (q.get('scroll') === 'teams' && teamsSection) {
    setTimeout(() => window.scrollTo({ top: teamsSection.offsetTop, behavior: 'instant' }), 80);
  }
}

function buildMinimapTerrain() {
  if (!wasm || typeof wasm.minimap_rgba_ptr !== 'function') {
    state.minimapTerrainCanvas = null;
    return;
  }
  const sz = wasm.minimap_size();
  const ptr = wasm.minimap_rgba_ptr();
  if (!sz || !ptr) return;
  const rgba = new Uint8ClampedArray(wasm.memory.buffer, ptr, sz * sz * 4).slice();
  const c = document.createElement('canvas');
  c.width = sz;
  c.height = sz;
  c.getContext('2d').putImageData(new ImageData(rgba, sz, sz), 0, 0);
  state.minimapTerrainCanvas = c;
}

function compassLabel(radYaw) {
  // World forward angle: atan2(dx, dz) where 0 = +Z (S), PI = -Z (N), +PI/2 = +X (E), -PI/2 = -X (O)
  const deg = ((radYaw * 180) / Math.PI + 360) % 360;
  const dirs = ['S', 'SE', 'E', 'NE', 'N', 'NO', 'O', 'SO'];
  return dirs[Math.round(deg / 45) % 8];
}

function renderMinimap(eye, lookTarget, fovDeg, aspect, players, borderInfo) {
  if (!mctx || !meta) return;
  const w = minimapCanvas.width;
  const h = minimapCanvas.height;
  const half = Math.max(16, meta.half_size || 64);
  const toPx = (wx, wz) => [((wx + half) / (half * 2)) * w, ((wz + half) / (half * 2)) * h];

  mctx.clearRect(0, 0, w, h);
  mctx.imageSmoothingEnabled = false;
  if (state.minimapTerrainCanvas) {
    mctx.drawImage(state.minimapTerrainCanvas, 0, 0, w, h);
  } else {
    mctx.fillStyle = '#0e131a';
    mctx.fillRect(0, 0, w, h);
  }

  // Subtle chunk grid overlay
  mctx.strokeStyle = 'rgba(255, 255, 255, 0.06)';
  mctx.lineWidth = 1;
  const step = (16 / (half * 2)) * w;
  if (step >= 10) {
    mctx.beginPath();
    for (let x = step; x < w; x += step) {
      mctx.moveTo(x, 0); mctx.lineTo(x, h);
    }
    for (let y = step; y < h; y += step) {
      mctx.moveTo(0, y); mctx.lineTo(w, y);
    }
    mctx.stroke();
  }

  // Live world border square
  if (borderInfo) {
    const [cx, cz, bsz, shrinking] = borderInfo;
    const hs = bsz * 0.5;
    const [x0, y0] = toPx(cx - hs, cz - hs);
    const [x1, y1] = toPx(cx + hs, cz + hs);
    mctx.strokeStyle = shrinking ? 'rgba(239, 68, 68, 0.92)' : 'rgba(92, 200, 220, 0.85)';
    mctx.lineWidth = 2.5;
    mctx.strokeRect(x0, y0, x1 - x0, y1 - y0);
  }

  // Recent death markers in active dimension (red X)
  for (const d of meta.deaths) {
    if (d.tick > state.tick) continue;
    if (state.dimsMask > 1 && (d.dim ?? 0) !== state.activeDim) continue;
    const [dx, dz] = toPx(d.x, d.z);
    mctx.strokeStyle = 'rgba(239, 68, 68, 0.72)';
    mctx.lineWidth = 2;
    mctx.beginPath();
    mctx.moveTo(dx - 4, dz - 4); mctx.lineTo(dx + 4, dz + 4);
    mctx.moveTo(dx + 4, dz - 4); mctx.lineTo(dx - 4, dz + 4);
    mctx.stroke();
  }

  // Live 3D Camera Position + Glowing FOV Vision Cone (shows where you are & what part of the world you see!)
  const [ex, ez] = toPx(eye[0], eye[2]);
  const [tx, tz] = toPx(lookTarget[0], lookTarget[2]);
  const fwdX = lookTarget[0] - eye[0];
  const fwdZ = lookTarget[2] - eye[2];
  const horizLen = Math.hypot(fwdX, fwdZ);
  const heading = horizLen > 0.001
    ? Math.atan2(fwdX, fwdZ)
    : Math.atan2(-Math.sin(state.camYaw), -Math.cos(state.camYaw));

  // Horizontal FOV cone in XZ plane
  const vFovRad = (fovDeg * Math.PI) / 180;
  const hFovHalf = Math.atan(Math.tan(vFovRad * 0.5) * Math.min(1.85, Math.max(0.8, aspect)));
  const coneLenPx = Math.max(54, Math.min(140, (Math.hypot(tx - ex, tz - ez) * 1.45) + 46));
  const a1 = heading - hFovHalf;
  const a2 = heading + hFovHalf;

  // Draw glowing gold-cyan FOV wedge
  const cxClamp = Math.max(-40, Math.min(w + 40, ex));
  const czClamp = Math.max(-40, Math.min(h + 40, ez));
  const grad = mctx.createRadialGradient(cxClamp, czClamp, 4, cxClamp, czClamp, coneLenPx);
  grad.addColorStop(0, 'rgba(255, 216, 115, 0.50)');
  grad.addColorStop(0.55, 'rgba(92, 200, 220, 0.24)');
  grad.addColorStop(1, 'rgba(92, 200, 220, 0.02)');
  mctx.fillStyle = grad;
  mctx.beginPath();
  mctx.moveTo(cxClamp, czClamp);
  mctx.lineTo(cxClamp + Math.sin(a1) * coneLenPx, czClamp + Math.cos(a1) * coneLenPx);
  mctx.lineTo(cxClamp + Math.sin(a2) * coneLenPx, czClamp + Math.cos(a2) * coneLenPx);
  mctx.closePath();
  mctx.fill();

  mctx.strokeStyle = 'rgba(255, 216, 115, 0.78)';
  mctx.lineWidth = 1.6;
  mctx.beginPath();
  mctx.moveTo(cxClamp + Math.sin(a1) * coneLenPx, czClamp + Math.cos(a1) * coneLenPx);
  mctx.lineTo(cxClamp, czClamp);
  mctx.lineTo(cxClamp + Math.sin(a2) * coneLenPx, czClamp + Math.cos(a2) * coneLenPx);
  mctx.stroke();

  // Look-target crosshair in Orbit mode
  if (state.camMode === 'orbit') {
    mctx.strokeStyle = 'rgba(255, 216, 115, 0.85)';
    mctx.lineWidth = 1.6;
    mctx.beginPath();
    mctx.arc(tx, tz, 5, 0, Math.PI * 2);
    mctx.stroke();
  }

  // Live players in active dimension on the minimap
  for (const p of players) {
    if (!p.alive) continue;
    if (state.dimsMask > 1 && p.dim !== state.activeDim) continue;
    const [px, pz] = toPx(p.x, p.z);
    const isFollow = state.followSlot === p.slot;
    mctx.fillStyle = p.color;
    mctx.beginPath();
    mctx.arc(px, pz, isFollow ? 6.2 : 4.2, 0, Math.PI * 2);
    mctx.fill();
    mctx.strokeStyle = isFollow ? '#ffd873' : '#0b0d10';
    mctx.lineWidth = isFollow ? 2.4 : 1.5;
    mctx.stroke();
  }

  // Camera eye marker (bright gold chevron/dot)
  const dotX = Math.max(7, Math.min(w - 7, ex));
  const dotZ = Math.max(7, Math.min(h - 7, ez));
  mctx.fillStyle = '#ffd873';
  mctx.beginPath();
  mctx.arc(dotX, dotZ, 5.2, 0, Math.PI * 2);
  mctx.fill();
  mctx.strokeStyle = '#101216';
  mctx.lineWidth = 2;
  mctx.stroke();

  // Compass + exact world XYZ readout
  if (minimapCompass) minimapCompass.textContent = compassLabel(heading);
  if (minimapCoords) {
    const rx = Math.round(eye[0] + (meta.origin_x || 0));
    const ry = Math.round(eye[1]);
    const rz = Math.round(eye[2] + (meta.origin_z || 0));
    minimapCoords.textContent = `X ${rx} · Y ${ry} · Z ${rz}`;
  }
}

function heartsHtml(hpHalves) {
  const h = Math.max(0, Math.round(hpHalves));
  let out = '';
  for (let i = 0; i < 10; i++) {
    const rem = h - i * 2;
    const cls = rem >= 2 ? 'replay-heart-full' : rem === 1 ? 'replay-heart-half' : 'replay-heart-empty';
    out += `<span class="replay-heart ${cls}"></span>`;
  }
  return out;
}

function buildActivityFeed() {
  const nameOf = (slot) => meta.roster.find(r => r.slot === slot)?.name ?? `#${slot}`;
  const evs = [];
  const isPve = meta.mode === 'pve' || Boolean(meta.pve_meta && meta.pve_meta.structure_id);

  if (isPve) {
    const pm = meta.pve_meta || {};
    const sname = stripMm(pm.structure_name || pm.structure_id || 'PvE');
    const rname = pm.player || meta.roster?.[0]?.name || 'Jugador';
    evs.push({ tick: 0, kind: 'episode', text: `Run PvE: ${sname}` });
    evs.push({ tick: 0, kind: 'join', name: rname, slot: 0, text: `entró a ${sname}` });
    for (const mk of (meta.markers || [])) {
      evs.push({
        tick: mk.tick,
        kind: mk.kind || 'world',
        slot: 0,
        text: mk.label,
      });
    }
    for (const d of (meta.deaths || [])) {
      evs.push({
        tick: d.tick,
        kind: 'death',
        victim: d.victim,
        name: nameOf(d.victim),
        x: d.x, y: d.y, z: d.z,
        text: 'murió durante el run',
      });
    }
    evs.sort((a, b) => a.tick - b.tick);
    state.feedEvents = evs;
    state.feedShownCount = 0;
    state.feedPinned = true;
    if (feedList) feedList.innerHTML = '';
    if (eventCountEl) eventCountEl.textContent = `${evs.length} eventos`;
    return;
  }

  const pm = meta.pve_meta || {};
  const isUhc = meta.mode === 'uhc' || pm.kind === 'uhc';
  const isMeetups = !isUhc && (meta.mode === 'meetups' || pm.kind === 'meetups');

  // Episode start banner
  if (isUhc) {
    const tm = pm.team_mode || 'FFA';
    const ws = pm.world_size ? `${pm.world_size}×${pm.world_size}` : `±${meta.half_size}`;
    evs.push({ tick: 0, kind: 'episode', text: `UHC · ${tm} (${ws})` });
    evs.push({ tick: 0, kind: 'world', text: `${meta.roster.length} jugadores desplegados` });
    if (Array.isArray(pm.scenarios) && pm.scenarios.length > 0) {
      evs.push({ tick: 1, kind: 'world', text: `Escenarios: ${pm.scenarios.join(', ')}` });
    }
    for (const mk of (meta.markers || [])) {
      if ((mk.kind === 'kill' || mk.kind === 'death') && (meta.deaths?.length || 0) > 0) continue;
      const mappedKind = (mk.kind === 'win' || mk.kind === 'chapter' || mk.kind === 'pvp' || mk.kind === 'showdown')
        ? 'episode'
        : (mk.kind === 'latejoin' || mk.kind === 'revive')
          ? 'join'
          : 'world';
      evs.push({ tick: mk.tick, kind: mappedKind, text: mk.label });
    }
  } else if (isMeetups) {
    const kit = stripMm(pm.kit_name || 'Meetups 24/7');
    const tm = (pm.team_mode || 'FFA').toUpperCase();
    const rTag = pm.round_index ? ` #${pm.round_index}` : '';
    evs.push({ tick: 0, kind: 'episode', text: `Meetups${rTag} · ${kit} (${tm})` });
    evs.push({ tick: 0, kind: 'world', text: `${meta.roster.length} jugadores desplegados en el Overworld` });
    if (Array.isArray(pm.scenarios) && pm.scenarios.length > 0) {
      evs.push({ tick: 1, kind: 'world', text: `Escenarios: ${pm.scenarios.join(', ')}` });
    }
    for (const mk of (meta.markers || [])) {
      // Skip kill/death markers when real ReplayEvent::Death already records them with coordinates
      if ((mk.kind === 'kill' || mk.kind === 'death') && (meta.deaths?.length || 0) > 0) continue;
      const mappedKind = mk.kind === 'win' ? 'episode' : 'world';
      evs.push({ tick: mk.tick, kind: mappedKind, text: mk.label });
    }
  } else {
    evs.push({ tick: 0, kind: 'episode', text: 'Comienza la partida' });
    for (let i = 0; i < Math.min(4, meta.roster.length); i++) {
      evs.push({ tick: 0, kind: 'join', name: meta.roster[i].name, slot: meta.roster[i].slot, text: 'se unió a la arena' });
    }
    if (meta.roster.length > 4) {
      evs.push({ tick: 2, kind: 'world', text: `${meta.roster.length} jugadores desplegados en ${meta.dimension === 'nether' ? 'el Nether' : 'el Overworld'}` });
    }
  }

  // Real deaths from the recorded replay
  meta.deaths.forEach((d) => {
    const vName = nameOf(d.victim);
    const kName = d.killer != null ? nameOf(d.killer) : null;
    evs.push({
      tick: d.tick,
      kind: 'death',
      victim: d.victim,
      killer: d.killer,
      name: vName,
      killerName: kName,
      dim: d.dim ?? 0,
      x: d.x,
      y: d.y,
      z: d.z,
      text: kName ? `murió a manos de ${kName}` : 'murió en la partida',
    });
  });

  // Notable combat events (shield blocks & crits, cleanly throttled every >= 25 ticks)
  let lastCombatTick = -40;
  for (const h of meta.hits || []) {
    if (!h.blocked && !h.crit) continue;
    if (h.tick - lastCombatTick < 28) continue;
    lastCombatTick = h.tick;
    const vName = nameOf(h.victim);
    const aName = h.attacker != null ? nameOf(h.attacker) : null;
    evs.push({
      tick: h.tick,
      kind: 'combat',
      slot: h.victim,
      name: vName,
      attackerName: aName,
      blocked: h.blocked,
      damage: h.damage,
      text: h.blocked
        ? (aName ? `bloqueó con escudo a ${aName}` : 'bloqueó un impacto con escudo')
        : (aName ? `recibió crítico (${(h.damage / 2).toFixed(1)}♥) de ${aName}` : `recibió golpe crítico`),
    });
  }

  evs.sort((a, b) => a.tick - b.tick);
  state.feedEvents = evs;
  state.feedShownCount = 0;
  state.feedPinned = true;
  if (feedList) feedList.innerHTML = '';
  if (eventCountEl) eventCountEl.textContent = `${evs.length} eventos`;
}

function renderFeedRow(e) {
  const row = document.createElement('div');
  row.className = `feed-item feed-${e.kind}`;
  const tSpan = document.createElement('span');
  tSpan.className = 'feed-time';
  tSpan.textContent = fmtTicks(e.tick);
  const body = document.createElement('span');
  body.className = 'feed-body';

  const makeNick = (name) => {
    const chip = document.createElement('span');
    chip.className = 'feed-nick';
    const img = document.createElement('img');
    img.className = 'feed-head';
    img.src = `https://minotar.net/helm/${encodeURIComponent(name)}/32.png`;
    img.alt = '';
    img.loading = 'lazy';
    img.onerror = () => { img.style.display = 'none'; };
    chip.appendChild(img);
    chip.appendChild(document.createTextNode(name));
    return chip;
  };

  if (e.kind === 'episode') {
    body.textContent = e.text;
  } else if (e.kind === 'death') {
    const ic = document.createElement('span');
    ic.className = 'feed-icon';
    ic.textContent = '☠';
    body.appendChild(ic);
    body.appendChild(makeNick(e.name));
    body.appendChild(document.createTextNode(e.killerName ? ' murió a manos de ' : ' murió'));
    if (e.killerName) body.appendChild(makeNick(e.killerName));
  } else if (e.kind === 'combat') {
    const ic = document.createElement('span');
    ic.className = 'feed-icon';
    ic.textContent = e.blocked ? '🛡' : '⚔';
    body.appendChild(ic);
    body.appendChild(makeNick(e.name));
    body.appendChild(document.createTextNode(` ${e.text}`));
  } else if (e.kind === 'chat') {
    if (e.rank) {
      const tag = document.createElement('span');
      tag.className = 'feed-tag';
      tag.textContent = e.rank;
      body.appendChild(tag);
    }
    body.appendChild(makeNick(e.name));
    body.appendChild(document.createTextNode(`: ${e.text}`));
  } else if (e.kind === 'join') {
    body.appendChild(makeNick(e.name));
    body.appendChild(document.createTextNode(` ${e.text}`));
  } else {
    body.textContent = `🌐 ${e.text}`;
  }

  row.appendChild(tSpan);
  row.appendChild(body);
  row.title = 'Clic para ir a este instante';
  row.addEventListener('click', () => {
    state.tick = Math.max(0, e.tick - 12);
    if (e.x != null) {
      if (state.dimsMask > 1 && e.dim != null && e.dim !== state.activeDim) {
        switchDimension(e.dim, true);
      }
      state.camTarget = [e.x, (e.y ?? state.surfaceBaseY) + 1.2, e.z];
      state.followSlot = null;
      if (state.camMode !== 'orbit') setCamMode('orbit');
      if (state.camDist > 26) state.camDist = 16;
      updateRosterHighlights();
      pumpDirtyMeshes(256);
    } else if (e.slot != null) {
      state.followSlot = e.slot;
      if (state.camMode === 'fly') setCamMode('orbit');
      if (state.camDist > 24) state.camDist = 14;
      updateRosterHighlights();
    }
  });
  return row;
}

function syncActivityFeed(curTick) {
  if (!feedList || !state.feedEvents.length) return;
  let target = 0;
  while (target < state.feedEvents.length && state.feedEvents[target].tick <= curTick) {
    target++;
  }
  if (target === state.feedShownCount) return;

  if (target < state.feedShownCount) {
    while (state.feedShownCount > target && feedList.lastChild) {
      feedList.lastChild.remove();
      state.feedShownCount--;
    }
  } else {
    const frag = document.createDocumentFragment();
    while (state.feedShownCount < target) {
      frag.appendChild(renderFeedRow(state.feedEvents[state.feedShownCount]));
      state.feedShownCount++;
    }
    feedList.appendChild(frag);
  }
  if (state.feedPinned) {
    feedList.scrollTop = feedList.scrollHeight;
  }
}

function renderRosterAndFeed() {
  function escapeHtml(value) {
    return String(value ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }
  function safeCssColor(value) {
    const s = String(value ?? '').trim();
    return /^#[0-9a-fA-F]{3,8}$|^rgb\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}\s*\)$|^hsl\(\s*\d{1,3}\s*,\s*\d{1,3}%\s*,\s*\d{1,3}%\s*\)$|^[a-zA-Z]{3,20}$/.test(s)
      ? s
      : '#94a3b8';
  }
  rosterList.innerHTML = '';
  aliveCountEl.textContent = String(meta.roster.length);
  if (totalCountEl) totalCountEl.textContent = String(meta.roster.length);
  const dimCode = meta.dimension === 'nether' ? 'NETHER' : meta.dimension === 'end' ? 'END' : 'OW';
  for (const r of meta.roster) {
    const el = document.createElement('div');
    el.className = 'replay-player';
    el.dataset.slot = String(r.slot);
    const safeColor = safeCssColor(r.color);
    const safeName = escapeHtml(r.name);
    const safeDim = escapeHtml(meta.dimension || 'overworld');
    el.innerHTML = `
      <div class="replay-player-head-wrap" style="border-color:${safeColor}">
        <canvas id="head-${r.slot}" width="16" height="16"></canvas>
      </div>
      <div class="replay-player-body">
        <div class="replay-player-row1">
          <span class="replay-player-name">${safeName}</span>
          <img id="pitem-${r.slot}" class="roster-item-icon" alt="" hidden>
          <span class="replay-player-dim" id="pdim-${r.slot}" data-dim="${safeDim}">${dimCode}</span>
        </div>
        <div class="replay-player-row2">
          <span class="replay-player-hearts" id="phearts-${r.slot}">${heartsHtml(20)}</span>
          <span class="replay-player-status" id="php-${r.slot}">10.0♥</span>
        </div>
      </div>`;
    el.addEventListener('click', () => {
      state.followSlot = state.followSlot === r.slot ? null : r.slot;
      if (state.followSlot !== null) {
        if (state.camMode === 'fly') setCamMode('orbit');
        if (state.camDist > 24) state.camDist = 14;
      } else if (state.camMode === 'pov') {
        setCamMode('orbit');
      }
      state.lastLoadoutKey = '';
      state.lastProfileKey = '';
      updateRosterHighlights();
    });
    el.addEventListener('dblclick', () => {
      state.followSlot = r.slot;
      state.lastLoadoutKey = '';
      state.lastProfileKey = '';
      setCamMode(state.camMode === 'pov' ? 'orbit' : 'pov');
    });
    rosterList.appendChild(el);
    const sk = skinStore.get(r.name);
    if (sk?.img) drawSkinFaceToCanvas(document.getElementById(`head-${r.slot}`), sk.img);
  }

  deathMarkersEl.innerHTML = '';
  if (meta.duration_ticks > 0) {
    for (const mk of (meta.markers || [])) {
      if (!['pvp', 'border', 'win', 'ironman', 'revive', 'showdown', 'chapter'].includes(mk.kind)) continue;
      if (mk.kind === 'chapter' && mk.tick < 20) continue;
      const pip = document.createElement('div');
      pip.className = `death-pip mk-${mk.kind}`;
      pip.style.left = `${Math.min(100, (mk.tick / meta.duration_ticks) * 100)}%`;
      pip.title = `${fmtTicks(mk.tick)} — ${mk.label}`;
      deathMarkersEl.appendChild(pip);
    }
    for (const d of meta.deaths) {
      const pip = document.createElement('div');
      pip.className = 'death-pip';
      pip.style.left = `${Math.min(100, (d.tick / meta.duration_ticks) * 100)}%`;
      deathMarkersEl.appendChild(pip);
    }
  }
  buildActivityFeed();
  syncActivityFeed(Math.floor(state.tick));
  renderTeamsSectionSkeleton();
}

const TEAM_NAMES_BY_COLOR = {
  '#ef4444': 'Equipo Rojo',
  '#3b82f6': 'Equipo Azul',
  '#22c55e': 'Equipo Verde',
  '#facc15': 'Equipo Amarillo',
  '#a855f7': 'Equipo Morado',
  '#f97316': 'Equipo Naranja',
  '#06b6d4': 'Equipo Cian',
  '#ec4899': 'Equipo Rosa',
  '#38bdf8': 'Equipo Celeste',
  '#e11d48': 'Equipo Carmesí',
  '#10b981': 'Equipo Esmeralda',
  '#f59e0b': 'Equipo Ámbar',
};

function groupRosterIntoTeams(roster) {
  // Prefer explicit UHC team metadata when present.
  const metaTeams = meta?.pve_meta?.teams;
  if (Array.isArray(metaTeams) && metaTeams.length > 0) {
    const byName = new Map(roster.map(r => [r.name.toLowerCase(), r]));
    const assigned = new Set();
    const out = [];
    for (const t of metaTeams) {
      const members = [];
      for (const m of (t.members || [])) {
        const r = byName.get(String(m).toLowerCase());
        if (r && !assigned.has(r.slot)) {
          assigned.add(r.slot);
          members.push(r);
        }
      }
      if (members.length > 0) {
        const prefix = t.prefix ? `[${t.prefix}] ` : '';
        out.push({
          color: t.color || members[0].color || '#38bdf8',
          name: `${prefix}${t.name || 'Equipo'}`,
          members,
        });
      }
    }
    const leftovers = roster.filter(r => !assigned.has(r.slot));
    if (leftovers.length > 0) {
      out.push({ color: '#94a3b8', name: 'Otros', members: leftovers });
    }
    if (out.length > 0) {
      out.sort((a, b) => b.members.length - a.members.length || a.name.localeCompare(b.name));
      return out;
    }
  }
  const byColor = new Map();
  for (const r of roster) {
    const key = (r.color || '#38bdf8').toLowerCase();
    let entry = byColor.get(key);
    if (!entry) {
      entry = {
        color: r.color || '#38bdf8',
        name: TEAM_NAMES_BY_COLOR[key] || `Equipo ${key.toUpperCase()}`,
        members: [],
      };
      byColor.set(key, entry);
    }
    entry.members.push(r);
  }
  const teams = Array.from(byColor.values());
  teams.sort((a, b) => b.members.length - a.members.length || a.name.localeCompare(b.name));
  return teams;
}

function isWeaponItem(shortName) {
  if (!shortName) return false;
  return (
    shortName.endsWith('_sword') ||
    shortName.endsWith('_axe') ||
    shortName === 'bow' ||
    shortName === 'crossbow' ||
    shortName === 'trident' ||
    shortName === 'mace'
  );
}

function renderArmorSlotsHtml(armorIds) {
  const labels = ['Casco', 'Pechera', 'Pantalones', 'Botas'];
  let html = '';
  for (let i = 0; i < 4; i++) {
    const id = armorIds[i];
    const nm = (id && meta?.items?.[id]) || '';
    if (nm) requestItemTexture(nm);
    const url = nm ? itemUrls.get(nm) : null;
    if (nm) {
      const title = prettyItemName(nm);
      const inner = url
        ? `<img class="loadout-item-icon" src="${url}" alt="${title}">`
        : (() => {
            const rgb = armorTierRgb(nm);
            const col = rgb
              ? `rgb(${Math.round(rgb[0] * 255)},${Math.round(rgb[1] * 255)},${Math.round(rgb[2] * 255)})`
              : '#94a3b8';
            return `<span style="width:14px;height:14px;border-radius:3px;background:${col};display:block"></span>`;
          })();
      html += `<div class="loadout-slot has-item" title="${title}">${inner}</div>`;
    } else {
      html += `<div class="loadout-slot empty" title="${labels[i]} (vacío)"></div>`;
    }
  }
  return html;
}

function renderItemPillHtml(shortName) {
  requestItemTexture(shortName);
  const url = itemUrls.get(shortName);
  const label = prettyItemName(shortName);
  const icon = url
    ? `<img class="loadout-item-icon" src="${url}" alt="${label}">`
    : `<span style="width:12px;height:12px;border-radius:3px;background:#94a3b8;display:inline-block"></span>`;
  return `<span class="loadout-item-pill" title="${label}">${icon}<span>${label}</span></span>`;
}

function renderTeamsSectionSkeleton() {
  if (!teamsSection || !meta?.roster?.length) return;
  const teams = groupRosterIntoTeams(meta.roster);
  teamsSection.innerHTML = '';

  const header = document.createElement('div');
  header.className = 'replay-teams-header';
  header.innerHTML = `
    <h2 class="replay-teams-title">Equipamiento por equipo</h2>
    <span class="replay-teams-time" id="teamsTime">En ${fmtTicks(state.tick)}</span>
  `;
  teamsSection.appendChild(header);

  const grid = document.createElement('div');
  grid.className = 'replay-teams-grid';

  for (const team of teams) {
    const teamCard = document.createElement('article');
    teamCard.className = 'replay-team-card';

    const escHtml = (v) => String(v ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
    const safeColor = (v) => {
      const s = String(v ?? '').trim();
      return /^#[0-9a-fA-F]{3,8}$|^rgb\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}\s*\)$|^hsl\(\s*\d{1,3}\s*,\s*\d{1,3}%\s*,\s*\d{1,3}%\s*\)$|^[a-zA-Z]{3,20}$/.test(s)
        ? s
        : '#94a3b8';
    };
    const teamHead = document.createElement('header');
    teamHead.className = 'replay-team-header';
    teamHead.style.setProperty('--team-color', safeColor(team.color));
    teamHead.innerHTML = `
      <span class="replay-team-name">${escHtml(team.name)}</span>
      <span class="replay-team-count">${team.members.length}P</span>
    `;
    teamCard.appendChild(teamHead);

    const body = document.createElement('div');
    body.className = 'replay-team-body';

    for (const r of team.members) {
      const card = document.createElement('div');
      card.className = 'loadout-player-card';
      card.id = `tcard-${r.slot}`;
      card.dataset.slot = String(r.slot);
      const rName = escHtml(r.name);
      const rColor = safeColor(r.color);
      card.innerHTML = `
        <div class="loadout-player-header">
          <div class="replay-player-head-wrap" style="border-color:${rColor}">
            <canvas id="thead-${r.slot}" width="16" height="16"></canvas>
          </div>
          <span class="loadout-player-name" title="${rName}">${rName}</span>
          <span class="loadout-health" id="thearts-${r.slot}">${heartsHtml(20)}</span>
          <button type="button" class="loadout-go" data-slot="${r.slot}" title="Centrar y seguir en el visor 3D">Ir ⌖</button>
        </div>
        <div class="loadout-section">
          <div class="loadout-section-label">Armadura</div>
          <div class="loadout-armor-grid" id="tarmor-${r.slot}">${renderArmorSlotsHtml([0, 0, 0, 0])}</div>
        </div>
        <div class="loadout-section">
          <div class="loadout-section-label">Armas</div>
          <div class="loadout-weapons-row" id="tweapons-${r.slot}"><span class="loadout-empty-text">ninguno</span></div>
        </div>
        <div class="loadout-section">
          <div class="loadout-section-label">Items</div>
          <div class="loadout-items-grid" id="titems-${r.slot}"><span class="loadout-empty-text">ninguno</span></div>
        </div>
        <div class="loadout-section">
          <div class="loadout-section-label">Pociones</div>
          <div class="loadout-potions-row" id="tpotions-${r.slot}"><span class="loadout-empty-text">ninguno</span></div>
        </div>
      `;

      const goBtn = card.querySelector('.loadout-go');
      goBtn.addEventListener('click', () => {
        state.followSlot = r.slot;
        if (state.camMode === 'fly' || state.camMode === 'pov') setCamMode('orbit');
        state.camDist = 14;
        state.lastLoadoutKey = '';
        state.lastProfileKey = '';
        state.lastTeamsKey = '';
        updateRosterHighlights();
        window.scrollTo({ top: 0, behavior: 'smooth' });
      });

      body.appendChild(card);
    }

    teamCard.appendChild(body);
    grid.appendChild(teamCard);
  }

  teamsSection.appendChild(grid);
  for (const r of meta.roster) {
    const sk = skinStore.get(r.name);
    const cv = document.getElementById(`thead-${r.slot}`);
    if (sk?.img && cv) drawSkinFaceToCanvas(cv, sk.img);
  }
  state.lastTeamsKey = '';
  state.lastTeamsUpdateMs = 0;
}

function updateTeamsLoadouts(players, now) {
  if (!teamsSection || !meta) return;
  const force = state.lastTeamsKey === '';
  if (!force && now - state.lastTeamsUpdateMs < 200) return;
  state.lastTeamsUpdateMs = now;
  state.lastTeamsKey = `${Math.floor(state.tick)}|${itemUrls.size}`;

  const timeEl = document.getElementById('teamsTime');
  if (timeEl) timeEl.textContent = `En ${fmtTicks(state.tick)}`;

  const itemName = (id) => (id && meta?.items?.[id]) || '';
  for (const p of players) {
    const card = document.getElementById(`tcard-${p.slot}`);
    if (!card) continue;

    const onFire = (p.flags & FLAG_ON_FIRE) !== 0 ? 1 : 0;
    const isFollow = state.followSlot === p.slot ? 1 : 0;
    const heldNm = itemName(p.held);
    const offNm = itemName(p.offhand);
    const aNames = p.armor.map(itemName);
    const urlBits = [...aNames, heldNm, offNm].map(n => (n && itemUrls.get(n) ? '1' : '0')).join('');
    const sig = `${p.alive ? 1 : 0}|${Math.round(p.hp)}|${Math.round(p.abs)}|${onFire}|${isFollow}|${p.armor.join(',')}|${p.held}|${p.offhand}|${urlBits}`;
    if (card.dataset.sig === sig) continue;
    card.dataset.sig = sig;

    card.classList.toggle('dead', !p.alive);
    card.classList.toggle('following', isFollow === 1);

    const heartsEl = document.getElementById(`thearts-${p.slot}`);
    if (heartsEl) {
      heartsEl.innerHTML = p.alive
        ? heartsHtml(p.hp)
        : '<span class="loadout-dead-skull" title="Eliminado">☠</span>';
    }

    const armorEl = document.getElementById(`tarmor-${p.slot}`);
    if (armorEl) {
      armorEl.innerHTML = renderArmorSlotsHtml(p.armor);
    }

    const weapons = [];
    const items = [];
    const seen = new Set();
    for (const nm of [heldNm, offNm]) {
      if (!nm || seen.has(nm)) continue;
      seen.add(nm);
      if (isWeaponItem(nm)) weapons.push(nm);
      else items.push(nm);
    }

    const weaponsEl = document.getElementById(`tweapons-${p.slot}`);
    if (weaponsEl) {
      weaponsEl.innerHTML = weapons.length
        ? weapons.map(renderItemPillHtml).join('')
        : '<span class="loadout-empty-text">ninguno</span>';
    }

    const itemsEl = document.getElementById(`titems-${p.slot}`);
    if (itemsEl) {
      itemsEl.innerHTML = items.length
        ? items.map(renderItemPillHtml).join('')
        : '<span class="loadout-empty-text">ninguno</span>';
    }

    const potions = [];
    if (p.alive && p.abs > 0) {
      potions.push(`Absorción +${(p.abs / 2).toFixed(0)}💛`);
    }
    if (p.alive && onFire) {
      potions.push('En llamas 🔥');
    }
    const potionsEl = document.getElementById(`tpotions-${p.slot}`);
    if (potionsEl) {
      potionsEl.innerHTML = potions.length
        ? potions.map(lbl => `<span class="loadout-potion-pill">${lbl}</span>`).join('')
        : '<span class="loadout-empty-text">ninguno</span>';
    }
  }
}

function updateRosterHighlights() {
  for (const row of rosterList.querySelectorAll('.replay-player')) {
    const slot = Number(row.dataset.slot);
    row.classList.toggle('selected', state.followSlot === slot);
  }
  if (teamsSection) {
    for (const card of teamsSection.querySelectorAll('.loadout-player-card')) {
      const slot = Number(card.dataset.slot);
      card.classList.toggle('following', state.followSlot === slot);
    }
  }
  sidebarEl?.classList.toggle('has-profile', state.followSlot !== null);
  loadoutCard.hidden = state.followSlot === null;
  if (state.followSlot === null && detailBody) {
    detailBody.innerHTML = '<p class="replay-empty-detail">Haz clic en un jugador para seguirlo y ver su equipo</p>';
  }
}

function updatePlayerProfile(p) {
  if (!detailBody || !p) return;
  const itemName = (id) => (id && meta?.items?.[id]) || '';
  const rx = Math.round(p.x + (meta.origin_x || 0));
  const ry = Math.round(p.y);
  const rz = Math.round(p.z + (meta.origin_z || 0));
  const slotsData = [
    { id: p.armor[0], tag: 'C' },
    { id: p.armor[1], tag: 'P' },
    { id: p.armor[2], tag: 'G' },
    { id: p.armor[3], tag: 'B' },
    { id: p.held,     tag: 'M' },
    { id: p.offhand,  tag: 'O' },
  ];
  const key = `${p.slot}|${p.alive}|${Math.round(p.hp)}|${rx},${ry},${rz}|${slotsData.map(s => `${s.id}:${itemUrls.get(itemName(s.id)) ? 1 : 0}`).join(',')}`;
  if (key === state.lastProfileKey) return;
  state.lastProfileKey = key;

  const statusText = !p.alive
    ? 'ELIMINADO'
    : p.blockProg > 0.2
    ? 'BLOQUEANDO 🛡'
    : (p.flags & FLAG_ON_FIRE) !== 0
    ? 'EN LLAMAS 🔥'
    : 'VIVO';

  let slotsHtml = '';
  for (const s of slotsData) {
    const nm = itemName(s.id);
    if (nm) requestItemTexture(nm);
    const url = itemUrls.get(nm);
    const inner = url
      ? `<img src="${url}" alt="${prettyItemName(nm)}">`
      : nm
      ? `<span style="width:12px;height:12px;border-radius:3px;background:#94a3b8;display:block"></span>`
      : '';
    slotsHtml += `<div class="profile-slot" title="${prettyItemName(nm)}">${inner}<span class="slot-tag">${s.tag}</span></div>`;
  }

  const escHtml = (v) => String(v ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
  const safeColor = (() => {
    const s = String(p.color ?? '').trim();
    return /^#[0-9a-fA-F]{3,8}$|^rgb\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}\s*\)$|^hsl\(\s*\d{1,3}\s*,\s*\d{1,3}%\s*,\s*\d{1,3}%\s*\)$|^[a-zA-Z]{3,20}$/.test(s)
      ? s
      : '#94a3b8';
  })();
  detailBody.innerHTML = `
    <div class="profile-head-row">
      <canvas id="profileHeadCanvas" class="profile-head-canvas" width="32" height="32" style="border-color:${safeColor}"></canvas>
      <div>
        <h4 class="profile-title" style="color:${safeColor}">${escHtml(p.name)}</h4>
        <div class="profile-sub">${escHtml(statusText)}</div>
      </div>
    </div>
    <div class="replay-detail-row"><span class="replay-detail-label">Vida</span><span class="replay-detail-val">${p.alive ? `${(p.hp / 2).toFixed(1)}♥` : '☠'}${p.abs > 0 ? ` (+${(p.abs / 2).toFixed(0)}💛)` : ''}</span></div>
    <div class="replay-detail-row"><span class="replay-detail-label">Posición</span><span class="replay-detail-val">${rx}, ${ry}, ${rz}</span></div>
    <div class="replay-detail-row"><span class="replay-detail-label">Dimensión</span><span class="replay-detail-val">${meta.dimension === 'nether' ? 'Nether' : 'Overworld'}</span></div>
    <div class="replay-detail-row"><span class="replay-detail-label">Mano</span><span class="replay-detail-val">${escHtml(prettyItemName(itemName(p.held)))}</span></div>
    <div class="profile-slots-grid">${slotsHtml}</div>
  `;
  const sk = skinStore.get(p.name);
  const phc = document.getElementById('profileHeadCanvas');
  if (sk?.img && phc) drawSkinFaceToCanvas(phc, sk.img);
}


function updatePovHealthHud(player) {
  if (!povHealthHud) return;
  const show = state.camMode === 'pov' && Boolean(player);
  if (!show) {
    povHealthHud.hidden = true;
    return;
  }
  povHealthHud.hidden = false;
  if (povHealthName && povHealthName.textContent !== player.name) {
    povHealthName.textContent = player.name;
    if (povHealthHead) povHealthHead.src = `https://minotar.net/helm/${encodeURIComponent(player.name)}/32.png`;
  }
  const hpHalves = Math.max(0, Math.round(player.hp));
  const absHalves = Math.max(0, Math.round(player.abs || 0));
  if (povHealthNum) {
    const absTxt = absHalves > 0 ? ` +${(absHalves / 2).toFixed(1)}` : '';
    povHealthNum.textContent = `${(hpHalves / 2).toFixed(1)} ♥${absTxt}`;
  }
  if (povHctx && povHealthHearts) {
    const absHearts = Math.ceil(absHalves / 2);
    const totalHearts = 10 + absHearts;
    const hSize = 18;
    const step = 18;
    const needW = Math.max(180, totalHearts * step + 2);
    if (povHealthHearts.width !== needW) povHealthHearts.width = needW;
    povHctx.clearRect(0, 0, povHealthHearts.width, povHealthHearts.height);
    povHctx.imageSmoothingEnabled = false;
    for (let i = 0; i < 10; i++) {
      const x = i * step;
      const rem = hpHalves - i * 2;
      if (heartSprites) {
        povHctx.drawImage(heartSprites.container, x, 1, hSize, hSize);
        if (rem >= 2) povHctx.drawImage(heartSprites.full, x, 1, hSize, hSize);
        else if (rem === 1 && heartSprites.half) povHctx.drawImage(heartSprites.half, x, 1, hSize, hSize);
      } else {
        povHctx.fillStyle = rem >= 2 ? '#ef4444' : rem === 1 ? '#f87171' : '#334155';
        povHctx.fillRect(x + 2, 3, hSize - 4, hSize - 4);
      }
    }
    for (let i = 0; i < absHearts; i++) {
      const x = (10 + i) * step;
      const rem = absHalves - i * 2;
      if (heartSprites && heartSprites.absorbingFull) {
        povHctx.drawImage(heartSprites.container, x, 1, hSize, hSize);
        if (rem >= 2) povHctx.drawImage(heartSprites.absorbingFull, x, 1, hSize, hSize);
        else if (rem === 1 && heartSprites.absorbingHalf) povHctx.drawImage(heartSprites.absorbingHalf, x, 1, hSize, hSize);
      } else {
        povHctx.fillStyle = '#facc15';
        povHctx.fillRect(x + 2, 3, hSize - 4, hSize - 4);
      }
    }
  }
}

function updateLoadoutHud(p) {
  if (!p) {
    loadoutCard.hidden = true;
    return;
  }
  loadoutCard.hidden = false;
  const itemName = (id) => (id && meta?.items?.[id]) || '';
  const slotsData = [
    { id: p.armor[0], tag: 'H', hand: false },
    { id: p.armor[1], tag: 'C', hand: false },
    { id: p.armor[2], tag: 'L', hand: false },
    { id: p.armor[3], tag: 'B', hand: false },
    { id: p.held,     tag: 'M', hand: true },
    { id: p.offhand,  tag: 'O', hand: true },
  ];
  const key = `${p.slot}|${p.hp}|${p.abs}|${slotsData.map(s => `${s.id}:${itemUrls.get(itemName(s.id)) ? 1 : 0}`).join(',')}`;
  if (key === state.lastLoadoutKey) return;
  state.lastLoadoutKey = key;

  loadoutName.textContent = p.name;
  loadoutName.style.color = p.color;
  const absTxt = p.abs > 0 ? ` +${(p.abs / 2).toFixed(0)}💛` : '';
  loadoutHp.textContent = p.alive ? `${(p.hp / 2).toFixed(1)}♥${absTxt}` : 'Eliminated';

  const sk = skinStore.get(p.name);
  if (sk?.img) drawSkinFaceToCanvas(loadoutFace, sk.img);
  loadoutFace.style.borderColor = p.color;

  loadoutSlots.innerHTML = '';
  for (const s of slotsData) {
    const nm = itemName(s.id);
    if (nm) requestItemTexture(nm);
    const url = itemUrls.get(nm);
    const div = document.createElement('div');
    div.className = 'inv-slot' + (s.hand ? ' hand' : '');
    div.title = prettyItemName(nm);
    if (url) {
      div.innerHTML = `<img src="${url}" alt="${prettyItemName(nm)}"><span class="slot-tag">${s.tag}</span>`;
    } else if (nm) {
      const rgb = armorTierRgb(nm);
      const col = rgb ? `rgb(${Math.round(rgb[0]*255)},${Math.round(rgb[1]*255)},${Math.round(rgb[2]*255)})` : '#94a3b8';
      div.innerHTML = `<span style="width:14px;height:14px;border-radius:3px;background:${col};display:block"></span><span class="slot-tag">${s.tag}</span>`;
    } else {
      div.innerHTML = `<span class="slot-tag">${s.tag}</span>`;
    }
    loadoutSlots.appendChild(div);
  }
}

// --- 3D Skinned Minecraft Character + Armor + Held Item Mesh Builders ---
function transformPt(lx, ly, lz, pivot, pitchRad, yawRad, base) {
  // Local pitch around X (limb swing / head look), then yaw around Y
  const cp = Math.cos(pitchRad), sp = Math.sin(pitchRad);
  const py = ly * cp - lz * sp;
  const pz = ly * sp + lz * cp;
  const tx = lx + pivot[0], ty = py + pivot[1], tz = pz + pivot[2];
  const cy = Math.cos(yawRad), sy = Math.sin(yawRad);
  return [
    base[0] + tx * cy + tz * sy,
    base[1] + ty,
    base[2] - tx * sy + tz * cy,
  ];
}

// Push one Minecraft UV-mapped cuboid (Mojang skin 64x64 or armor 64x32 UV net)
function pushSkinPart(out, base, yawRad, pivot, pitchRad, off, size, uvX, uvY, tw, th, td, texW = 64, texH = 64, mirrorX = false) {
  const [ox, oy, oz] = off;
  const [sx, sy, sz] = size;
  const x0 = ox - sx * 0.5, x1 = ox + sx * 0.5;
  const y0 = oy - sy * 0.5, y1 = oy + sy * 0.5;
  const z0 = oz - sz * 0.5, z1 = oz + sz * 0.5;

  const p = [
    transformPt(x0, y0, z0, pivot, pitchRad, yawRad, base), // 0: L-B-Back
    transformPt(x1, y0, z0, pivot, pitchRad, yawRad, base), // 1: R-B-Back
    transformPt(x1, y1, z0, pivot, pitchRad, yawRad, base), // 2: R-T-Back
    transformPt(x0, y1, z0, pivot, pitchRad, yawRad, base), // 3: L-T-Back
    transformPt(x0, y0, z1, pivot, pitchRad, yawRad, base), // 4: L-B-Front (+Z = Minecraft front!)
    transformPt(x1, y0, z1, pivot, pitchRad, yawRad, base), // 5: R-B-Front
    transformPt(x1, y1, z1, pivot, pitchRad, yawRad, base), // 6: R-T-Front
    transformPt(x0, y1, z1, pivot, pitchRad, yawRad, base), // 7: L-T-Front
  ];

  const invW = 1 / texW;
  const invH = 1 / texH;
  const quad = (i0, i1, i2, i3, u0, v0, u1, v1, shade) => {
    const ua = (mirrorX ? u1 : u0) * invW;
    const ub = (mirrorX ? u0 : u1) * invW;
    const va = v0 * invH;
    const vb = v1 * invH;
    const uvs = [[ua, vb], [ub, vb], [ub, va], [ua, va]];
    const idx = [i0, i1, i2, i0, i2, i3];
    const uvIdx = [0, 1, 2, 0, 2, 3];
    for (let k = 0; k < 6; k++) {
      const pt = p[idx[k]];
      const uv = uvs[uvIdx[k]];
      out.push(pt[0], pt[1], pt[2], uv[0], uv[1], shade);
    }
  };

  quad(4, 5, 6, 7, uvX + td, uvY + td, uvX + td + tw, uvY + td + th, 0.96);                       // Front (+Z)
  quad(1, 0, 3, 2, uvX + td + tw + td, uvY + td, uvX + td + tw + td + tw, uvY + td + th, 0.80);   // Back (-Z)
  if (mirrorX) {
    // Vanilla Cube.mirror swaps outer (-X) and inner (+X) face UV panels so left shoulder/boot mirrors right
    quad(0, 4, 7, 3, uvX + td + tw, uvY + td, uvX + td + tw + td, uvY + td + th, 0.86);           // Right (-X, inner)
    quad(5, 1, 2, 6, uvX, uvY + td, uvX + td, uvY + td + th, 0.88);                               // Left (+X, outer)
  } else {
    quad(0, 4, 7, 3, uvX, uvY + td, uvX + td, uvY + td + th, 0.86);                               // Right (-X, outer)
    quad(5, 1, 2, 6, uvX + td + tw, uvY + td, uvX + td + tw + td, uvY + td + th, 0.88);           // Left (+X, inner)
  }
  quad(7, 6, 2, 3, uvX + td, uvY, uvX + td + tw, uvY + td, 1.00);                                 // Top (+Y)
  quad(0, 1, 5, 4, uvX + td + tw, uvY, uvX + td + tw + tw, uvY + td, 0.62);                       // Bottom (-Y)
}

function pushSolidPart(out, base, yawRad, pivot, pitchRad, off, size, rgb, alpha) {
  const [ox, oy, oz] = off;
  const [sx, sy, sz] = size;
  const x0 = ox - sx * 0.5, x1 = ox + sx * 0.5;
  const y0 = oy - sy * 0.5, y1 = oy + sy * 0.5;
  const z0 = oz - sz * 0.5, z1 = oz + sz * 0.5;
  const p = [
    transformPt(x0, y0, z0, pivot, pitchRad, yawRad, base),
    transformPt(x1, y0, z0, pivot, pitchRad, yawRad, base),
    transformPt(x1, y1, z0, pivot, pitchRad, yawRad, base),
    transformPt(x0, y1, z0, pivot, pitchRad, yawRad, base),
    transformPt(x0, y0, z1, pivot, pitchRad, yawRad, base),
    transformPt(x1, y0, z1, pivot, pitchRad, yawRad, base),
    transformPt(x1, y1, z1, pivot, pitchRad, yawRad, base),
    transformPt(x0, y1, z1, pivot, pitchRad, yawRad, base),
  ];
  const faces = [
    [4, 5, 6, 7, 0.96], [1, 0, 3, 2, 0.78],
    [5, 1, 2, 6, 0.88], [0, 4, 7, 3, 0.84],
    [7, 6, 2, 3, 1.00], [0, 1, 5, 4, 0.58],
  ];
  for (const [i0, i1, i2, i3, sh] of faces) {
    const cr = rgb[0] * sh, cg = rgb[1] * sh, cb = rgb[2] * sh;
    for (const idx of [i0, i1, i2, i0, i2, i3]) {
      const pt = p[idx];
      out.push(pt[0], pt[1], pt[2], cr, cg, cb, alpha);
    }
  }
}

// Render vanilla-oriented 3D held weapon/tool/item with crisp 3D layered depth.
// In Minecraft 16x16 item PNGs, handle is bottom-left (u=0,v=1) and blade/tip is
// top-right (u=1,v=0).
function pushHeldItem3D(out, base, yawRad, pivot, armPitchRad, kind, isOffhand, blocking = false) {
  const pushDoubleQuad = (p0, p1, p2, p3, u0 = 0, v0 = 0, u1 = 1, v1 = 1, shade = 1.0) => {
    const q = [[p0, u0, v1], [p1, u1, v1], [p2, u1, v0], [p3, u0, v0]];
    for (const i of [0, 1, 2, 0, 2, 3, 2, 1, 0, 3, 2, 0]) {
      out.push(q[i][0][0], q[i][0][1], q[i][0][2], q[i][1], q[i][2], shade);
    }
  };

  if (kind === 'shield') {
    // Pixel-accurate 6-face UV mapping on Mojang 64x64 shield_base_nopattern.png:
    // Front studded wood plate (1,1)-(13,23), back wood plate (14,1)-(26,23),
    // iron rims (0,1)-(1,23), (13,1)-(14,23), (1,0)-(13,1), (13,0)-(25,1).
    let pts;
    if (blocking) {
      // Shield RAISED clearly out in front of the chestplate, studded face toward the attacker (+Z)
      const cx = isOffhand ? -0.18 : 0.18;
      const cy = -0.30;
      const cz = 0.36;
      const hx = 0.22, hy = 0.36, hz = 0.032;
      // Rotate ~20 deg inward around Y so it guards cleanly across the torso
      const ang = isOffhand ? 0.22 : -0.22;
      const ca = Math.cos(ang), sa = Math.sin(ang);
      const sp = (lx, ly, lz) => {
        const rx = lx * ca - lz * sa;
        const rz = lx * sa + lz * ca;
        return transformPt(cx + rx, cy + ly, cz + rz, pivot, armPitchRad * 0.45, yawRad, base);
      };
      pts = [
        sp(-hx, -hy, -hz), sp(hx, -hy, -hz), sp(hx, hy, -hz), sp(-hx, hy, -hz),
        sp(-hx, -hy, hz),  sp(hx, -hy, hz),  sp(hx, hy, hz),  sp(-hx, hy, hz),
      ];
    } else {
      // Shield DOWN at rest on the outer forearm
      const sideX = isOffhand ? 0.16 : -0.16;
      const cx = sideX, cy = -0.44, cz = 0.14;
      const hx = 0.032, hy = 0.36, hz = 0.21;
      pts = [
        transformPt(cx - hx, cy - hy, cz - hz, pivot, armPitchRad, yawRad, base),
        transformPt(cx + hx, cy - hy, cz - hz, pivot, armPitchRad, yawRad, base),
        transformPt(cx + hx, cy + hy, cz - hz, pivot, armPitchRad, yawRad, base),
        transformPt(cx - hx, cy + hy, cz - hz, pivot, armPitchRad, yawRad, base),
        transformPt(cx - hx, cy - hy, cz + hz, pivot, armPitchRad, yawRad, base),
        transformPt(cx + hx, cy - hy, cz + hz, pivot, armPitchRad, yawRad, base),
        transformPt(cx + hx, cy + hy, cz + hz, pivot, armPitchRad, yawRad, base),
        transformPt(cx - hx, cy + hy, cz + hz, pivot, armPitchRad, yawRad, base),
      ];
    }
    const sQuad = (i0, i1, i2, i3, u0, v0, u1, v1, shade) => {
      const q = [
        [pts[i0], u0 / 64, v1 / 64],
        [pts[i1], u1 / 64, v1 / 64],
        [pts[i2], u1 / 64, v0 / 64],
        [pts[i3], u0 / 64, v0 / 64],
      ];
      for (const k of [0, 1, 2, 0, 2, 3]) {
        out.push(q[k][0][0], q[k][0][1], q[k][0][2], q[k][1], q[k][2], shade);
      }
    };
    if (blocking) {
      sQuad(4, 5, 6, 7, 1, 1, 13, 23, 0.98);   // +Z outer studded plate facing attacker!
      sQuad(1, 0, 3, 2, 14, 1, 26, 23, 0.78);  // -Z inner wood back
      sQuad(0, 4, 7, 3, 0, 1, 1, 23, 0.88);    // -X rim
      sQuad(5, 1, 2, 6, 13, 1, 14, 23, 0.86);  // +X rim
      sQuad(7, 6, 2, 3, 1, 0, 13, 1, 1.00);    // +Y top rim
      sQuad(0, 1, 5, 4, 13, 0, 25, 1, 0.68);   // -Y bottom rim
    } else {
      if (isOffhand) {
        sQuad(5, 1, 2, 6, 1, 1, 13, 23, 0.96);   // +X outer (left arm)
        sQuad(0, 4, 7, 3, 14, 1, 26, 23, 0.80);  // -X inner
      } else {
        sQuad(0, 4, 7, 3, 1, 1, 13, 23, 0.96);   // -X outer (right arm)
        sQuad(5, 1, 2, 6, 14, 1, 26, 23, 0.80);  // +X inner
      }
      sQuad(4, 5, 6, 7, 0, 1, 1, 23, 0.88);      // +Z front rim
      sQuad(1, 0, 3, 2, 13, 1, 14, 23, 0.82);    // -Z back rim
      sQuad(7, 6, 2, 3, 1, 0, 13, 1, 1.00);      // +Y top rim
      sQuad(0, 1, 5, 4, 13, 0, 25, 1, 0.68);     // -Y bottom rim
    }
    return;
  }

  if (kind === 'handheld') {
    // Matches vanilla models/item/handheld.json ("rotation": [0, -90, 55], "scale": 0.85):
    // Handle is bottom-left (0,1), blade tip is top-right (1,0).
    // Arm pitched ~-0.34, tilt -0.96 rad (-55 deg) -> blade projects cleanly forward & ~10 deg up
    // (and axe cutting edge faces forward-down!).
    const size = 0.85;
    const tilt = -0.96;
    const ct = Math.cos(tilt), st = Math.sin(tilt);
    const gripU = 0.20, gripV = 0.80;
    const handY = -0.60, handZ = 0.04;

    const pt = (xOff, u, v) => {
      const dz = (u - gripU) * size;
      const dy = (gripV - v) * size;
      const rz = dz * ct - dy * st;
      const ry = dz * st + dy * ct;
      return transformPt(xOff, handY + ry, handZ + rz, pivot, armPitchRad, yawRad, base);
    };

    for (const [xOff, sh] of [[-0.018, 0.90], [0.0, 1.0], [0.018, 0.94]]) {
      pushDoubleQuad(
        pt(xOff, 0, 1),
        pt(xOff, 1, 1),
        pt(xOff, 1, 0),
        pt(xOff, 0, 0),
        0, 0, 1, 1, sh
      );
    }
    return;
  }

  if (kind === 'bow') {
    // In bow.png, the wooden bow belly (front) faces TOP-LEFT (u=0, v=0) and the bowstring
    // is along the BOTTOM-RIGHT (u=1, v=1). Arm is raised (-1.35 rad) so arm-local -Y is
    // world +Z (forward) and arm-local +Z is world +Y (vertical up).
    const size = 0.82;
    const gripU = 0.42, gripV = 0.42;
    const handY = -0.58, handZ = 0.04;
    const invSqrt2 = Math.SQRT1_2;

    const pt = (xOff, u, v) => {
      const du = (u - gripU) * size;
      const dv = (gripV - v) * size;
      const along = (-du + dv) * invSqrt2;  // +along = bow front (world +Z forward)
      const across = (du + dv) * invSqrt2;  // +across = top limb (world +Y up)
      const ly = handY - along * 0.98 + across * 0.20;
      const lz = handZ + along * 0.20 + across * 0.98;
      return transformPt(xOff, ly, lz, pivot, armPitchRad, yawRad, base);
    };

    for (const [xOff, sh] of [[-0.018, 0.90], [0.0, 1.0], [0.018, 0.95]]) {
      pushDoubleQuad(
        pt(xOff, 0, 1),
        pt(xOff, 1, 1),
        pt(xOff, 1, 0),
        pt(xOff, 0, 0),
        0, 0, 1, 1, sh
      );
    }
    return;
  }

  if (kind === 'crossbow') {
    // In crossbow_standby.png, stock/handle is BOTTOM-RIGHT (u=1, v=1) and front bow/stirrup
    // is TOP-LEFT (u=0, v=0). Aim straight forward along raised arm (-Y) with bow limbs
    // spread horizontally across +-X (slightly canted so the silhouette pops from every angle).
    const size = 0.82;
    const gripU = 0.65, gripV = 0.65;
    const handY = -0.58, handZ = 0.04;
    const invSqrt2 = Math.SQRT1_2;
    const roll = 0.24;
    const cr = Math.cos(roll), sr = Math.sin(roll);

    const pt = (thickOff, u, v) => {
      const du = (u - gripU) * size;
      const dv = (gripV - v) * size;
      const along = (-du + dv) * invSqrt2;  // +along = front stirrup (world +Z forward)
      const across = (du + dv) * invSqrt2;  // +-across = horizontal bow prod (+-X)
      const lx = across * cr - thickOff * sr;
      const lz = handZ + along * 0.20 + across * sr + thickOff * cr;
      const ly = handY - along * 0.98;
      return transformPt(lx, ly, lz, pivot, armPitchRad, yawRad, base);
    };

    for (const [tOff, sh] of [[-0.018, 0.90], [0.0, 1.0], [0.018, 0.95]]) {
      pushDoubleQuad(
        pt(tOff, 0, 1),
        pt(tOff, 1, 1),
        pt(tOff, 1, 0),
        pt(tOff, 0, 0),
        0, 0, 1, 1, sh
      );
    }
    return;
  }

  // Generic item (totem of undying, golden apple, ender pearl, buckets, blocks):
  // Held cleanly upright out in front of the fist so it never clips the chestplate.
  const size = 0.36;
  const outX = isOffhand ? 0.06 : -0.06;
  const handY = -0.62, handZ = 0.14;
  const angY = isOffhand ? -0.35 : 0.35;
  const cy = Math.cos(angY), sy = Math.sin(angY);
  const pt = (zDepth, u, v) => {
    const lx = (u - 0.5) * size;
    const ly = (0.5 - v) * size;
    const rx = lx * cy - zDepth * sy;
    const rz = lx * sy + zDepth * cy;
    return transformPt(outX + rx, handY + ly, handZ + rz, pivot, armPitchRad, yawRad, base);
  };
  for (const [zd, sh] of [[-0.014, 0.92], [0.014, 1.0]]) {
    pushDoubleQuad(
      pt(zd, 0, 1),
      pt(zd, 1, 1),
      pt(zd, 1, 0),
      pt(zd, 0, 0),
      0, 0, 1, 1, sh
    );
  }
}

function pushBorderWallsTextured(out, cx, cz, size, minY, maxY, scrollV) {
  const hs = size * 0.5;
  const y0 = minY, y1 = maxY + 32;
  const uMax = size * 0.5;        // vanilla scale: 2 blocks per 16x16 forcefield tile
  const vMax = (y1 - y0) * 0.5;
  const walls = [
    [[cx - hs, y0, cz - hs], [cx + hs, y0, cz - hs], [cx + hs, y1, cz - hs], [cx - hs, y1, cz - hs]],
    [[cx + hs, y0, cz + hs], [cx - hs, y0, cz + hs], [cx - hs, y1, cz + hs], [cx + hs, y1, cz + hs]],
    [[cx - hs, y0, cz + hs], [cx - hs, y0, cz - hs], [cx - hs, y1, cz - hs], [cx - hs, y1, cz + hs]],
    [[cx + hs, y0, cz - hs], [cx + hs, y0, cz + hs], [cx + hs, y1, cz + hs], [cx + hs, y1, cz - hs]],
  ];
  for (const [p0, p1, p2, p3] of walls) {
    const q = [
      [p0, 0, scrollV],
      [p1, uMax, scrollV],
      [p2, uMax, scrollV + vMax],
      [p3, 0, scrollV + vMax],
    ];
    for (const i of [0, 1, 2, 0, 2, 3]) {
      out.push(q[i][0][0], q[i][0][1], q[i][0][2], q[i][1], q[i][2], 1.0);
    }
  }
}

function pushBorderWalls(out, cx, cz, size, minY, maxY) {
  const hs = size * 0.5;
  const y0 = minY, y1 = maxY + 32;
  const r = 0.22, g = 0.74, b = 0.97, a = 0.20;
  const quads = [
    [[cx - hs, y0, cz - hs], [cx + hs, y0, cz - hs], [cx + hs, y1, cz - hs], [cx - hs, y1, cz - hs]],
    [[cx + hs, y0, cz + hs], [cx - hs, y0, cz + hs], [cx - hs, y1, cz + hs], [cx + hs, y1, cz + hs]],
    [[cx - hs, y0, cz + hs], [cx - hs, y0, cz - hs], [cx - hs, y1, cz - hs], [cx - hs, y1, cz + hs]],
    [[cx + hs, y0, cz - hs], [cx + hs, y0, cz + hs], [cx + hs, y1, cz + hs], [cx + hs, y1, cz - hs]],
  ];
  for (const [p0, p1, p2, p3] of quads) {
    for (const p of [p0, p1, p2, p0, p2, p3]) out.push(p[0], p[1], p[2], r, g, b, a);
  }
}

function resize() {
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const w = glCanvas.clientWidth, h = glCanvas.clientHeight;
  if (glCanvas.width !== Math.floor(w * dpr) || glCanvas.height !== Math.floor(h * dpr)) {
    glCanvas.width = Math.floor(w * dpr);
    glCanvas.height = Math.floor(h * dpr);
    overlayCanvas.width = Math.floor(w * dpr);
    overlayCanvas.height = Math.floor(h * dpr);
    octx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }
}

// --- Input handling ---
let dragMode = null, lastX = 0, lastY = 0;
glCanvas.addEventListener('contextmenu', e => e.preventDefault());
glCanvas.addEventListener('mousedown', e => {
  if (state.camMode === 'pov') {
    setCamMode('orbit');
  }
  if (state.camMode === 'fly') {
    dragMode = 'flylook';
  } else {
    dragMode = (e.button === 2 || e.shiftKey) ? 'pan' : 'orbit';
  }
  lastX = e.clientX; lastY = e.clientY;
});
window.addEventListener('mouseup', () => { dragMode = null; });
window.addEventListener('mousemove', e => {
  if (!dragMode) return;
  const dx = e.clientX - lastX, dy = e.clientY - lastY;
  lastX = e.clientX; lastY = e.clientY;
  if (dragMode === 'flylook') {
    state.camYaw -= dx * 0.0055;
    state.camPitch = Math.max(-1.50, Math.min(1.50, state.camPitch + dy * 0.0055));
  } else if (dragMode === 'orbit') {
    state.camYaw -= dx * 0.006;
    state.camPitch = Math.max(-1.45, Math.min(1.52, state.camPitch + dy * 0.006));
    state.topDown = state.camPitch > 1.4;
  } else if (dragMode === 'pan') {
    state.followSlot = null;
    updateRosterHighlights();
    const scale = state.camDist * 0.0016;
    const rx = Math.cos(state.camYaw), rz = -Math.sin(state.camYaw);
    const fx = -Math.sin(state.camYaw), fz = -Math.cos(state.camYaw);
    state.camTarget[0] -= (rx * dx - fx * dy) * scale;
    state.camTarget[2] -= (rz * dx - fz * dy) * scale;
  }
});
glCanvas.addEventListener('wheel', e => {
  e.preventDefault();
  // Shift + Scroll: adjust Y-Cut slice directly from the mouse!
  if (e.shiftKey && meta) {
    state.autoCut = false;
    updateCamModeUi();
    const step = e.deltaY > 0 ? -2 : 2;
    const cur = Number(ycutSlider.value);
    applyCutY(cur + step);
    return;
  }
  if (state.camMode === 'fly') {
    state.flySpeed = Math.max(3, Math.min(60, state.flySpeed * Math.exp(-e.deltaY * 0.0012)));
    updateCamModeUi();
    return;
  }
  if (state.camMode === 'pov') {
    setCamMode('orbit');
    state.camDist = 5.0;
    return;
  }
  state.camDist = Math.max(1.2, Math.min(420, state.camDist * Math.exp(e.deltaY * 0.0012)));
}, { passive: false });

window.addEventListener('keydown', e => {
  if (e.target.tagName === 'INPUT') return;
  if (e.code === 'Space') { e.preventDefault(); togglePlay(); return; }
  if (e.code === 'KeyF' && !e.repeat) {
    setCamMode(state.camMode === 'fly' ? 'orbit' : 'fly');
    return;
  }
  if (e.code === 'KeyV' && !e.repeat) {
    setCamMode(state.camMode === 'pov' ? 'orbit' : 'pov');
    return;
  }
  if (e.code === 'KeyM' && !e.repeat) {
    setMinimapVisible(!state.showMinimap);
    return;
  }
  if (e.code === 'KeyC' && !e.repeat) {
    state.autoCut = !state.autoCut;
    if (!state.autoCut && meta) applyCutY(meta.max_y + 1);
    updateCamModeUi();
    return;
  }
  if (e.code === 'Escape') {
    if (state.camMode === 'pov') setCamMode('orbit');
    state.followSlot = null;
    updateRosterHighlights();
    return;
  }
  state.keys.add(e.code);
});
window.addEventListener('keyup', e => state.keys.delete(e.code));

function showToast(msg) {
  if (!toastEl) return;
  toastEl.textContent = msg;
  toastEl.classList.add('show');
  setTimeout(() => toastEl.classList.remove('show'), 2200);
}

function togglePlay() {
  const endTick = state.stopTick || meta?.duration_ticks || 0;
  if (!state.playing && endTick > 0 && state.tick >= endTick - 0.5) {
    state.tick = 0;
  }
  state.playing = !state.playing;
  btnPlay.textContent = state.playing ? '⏸' : '▶';
}

btnPlay.addEventListener('click', togglePlay);
btnOrbitMode?.addEventListener('click', () => setCamMode('orbit'));
btnFlyMode.addEventListener('click', () => setCamMode(state.camMode === 'fly' ? 'orbit' : 'fly'));
btnPovMode.addEventListener('click', () => setCamMode(state.camMode === 'pov' ? 'orbit' : 'pov'));
btnCardPov?.addEventListener('click', () => setCamMode(state.camMode === 'pov' ? 'orbit' : 'pov'));
loopBtn?.addEventListener('click', () => {
  state.loop = !state.loop;
  loopBtn.classList.toggle('active', state.loop);
});

// Controls Ledger toggle (collapsed by default)
function setLedgerOpen(open) {
  controlsLedger?.classList.toggle('collapsed', !open);
  if (btnControlsToggle) {
    btnControlsToggle.setAttribute('aria-expanded', String(open));
    btnControlsToggle.textContent = open ? 'Controles ▾' : 'Controles ▴';
  }
}
btnControlsToggle?.addEventListener('click', () => {
  const isCollapsed = controlsLedger?.classList.contains('collapsed');
  setLedgerOpen(Boolean(isCollapsed));
});
btnHideLedger?.addEventListener('click', () => setLedgerOpen(false));

// Minimap 2D toggle (M shortcut + pill + header X)
function setMinimapVisible(visible) {
  state.showMinimap = visible;
  minimapCard?.classList.toggle('collapsed', !visible);
  btnToggleMinimap?.classList.toggle('active', visible);
}
btnToggleMinimap?.addEventListener('click', () => setMinimapVisible(!state.showMinimap));
btnHideMinimap?.addEventListener('click', () => setMinimapVisible(false));
document.getElementById('btnScrollTeams')?.addEventListener('click', () => {
  teamsSection?.scrollIntoView({ behavior: 'smooth', block: 'start' });
});

// Collapsible floating glass panels (Actividad & Jugadores)
const btnShowFeed = document.getElementById('btnShowFeed');
const btnShowSidebar = document.getElementById('btnShowSidebar');
document.getElementById('btnToggleFeed')?.addEventListener('click', () => {
  stageEl.classList.add('feed-collapsed');
  if (btnShowFeed) btnShowFeed.hidden = false;
});
btnShowFeed?.addEventListener('click', () => {
  stageEl.classList.remove('feed-collapsed');
  btnShowFeed.hidden = true;
});
document.getElementById('btnToggleSidebar')?.addEventListener('click', () => {
  stageEl.classList.add('sidebar-collapsed');
  if (btnShowSidebar) btnShowSidebar.hidden = false;
});
btnShowSidebar?.addEventListener('click', () => {
  stageEl.classList.remove('sidebar-collapsed');
  btnShowSidebar.hidden = true;
});

// Sidebar Profile controls (detail bar)
document.getElementById('detailBack')?.addEventListener('click', () => {
  state.followSlot = null;
  if (state.camMode === 'pov') setCamMode('orbit');
  updateRosterHighlights();
});
document.getElementById('detailPov')?.addEventListener('click', () => {
  setCamMode(state.camMode === 'pov' ? 'orbit' : 'pov');
});
document.getElementById('detailGo')?.addEventListener('click', () => {
  if (state.camMode === 'fly') setCamMode('orbit');
  state.camDist = 11;
});

// Actividad filter chips + pin-to-bottom jump
feedFilters?.querySelectorAll('[data-filter]').forEach(btn => {
  btn.addEventListener('click', () => {
    const next = btn.getAttribute('aria-pressed') !== 'true';
    btn.setAttribute('aria-pressed', String(next));
    feedPanel?.classList.toggle(`feed-off-${btn.dataset.filter}`, !next);
    if (state.feedPinned && feedList) feedList.scrollTop = feedList.scrollHeight;
  });
});
feedList?.addEventListener('scroll', () => {
  state.feedPinned = feedList.scrollHeight - feedList.scrollTop - feedList.clientHeight < 42;
  if (feedJump) feedJump.style.display = state.feedPinned ? 'none' : '';
});
feedJump?.addEventListener('click', () => {
  state.feedPinned = true;
  if (feedList) feedList.scrollTop = feedList.scrollHeight;
  feedJump.style.display = 'none';
});

// Interactive 2D Minimap click & drag -> teleport/pan 3D camera straight to that (X, Z)!
let minimapDragging = false;
function moveCameraFromMinimap(ev) {
  if (!meta) return;
  const rect = minimapCanvas.getBoundingClientRect();
  const nx = Math.max(0, Math.min(1, (ev.clientX - rect.left) / rect.width));
  const nz = Math.max(0, Math.min(1, (ev.clientY - rect.top) / rect.height));
  const half = Math.max(16, meta.half_size || 64);
  const wx = nx * half * 2 - half;
  const wz = nz * half * 2 - half;
  state.followSlot = null;
  updateRosterHighlights();
  if (state.camMode === 'pov') setCamMode('orbit');
  if (state.camMode === 'fly') {
    state.flyPos[0] = wx;
    state.flyPos[2] = wz;
  } else {
    state.camTarget[0] = wx;
    state.camTarget[2] = wz;
  }
}
minimapCanvas?.addEventListener('mousedown', e => { minimapDragging = true; moveCameraFromMinimap(e); });
window.addEventListener('mousemove', e => { if (minimapDragging) moveCameraFromMinimap(e); });
window.addEventListener('mouseup', () => { minimapDragging = false; });

// Theme toggle + Share button
document.getElementById('themeToggle')?.addEventListener('click', e => {
  const html = document.documentElement;
  const next = html.getAttribute('data-theme') === 'light' ? 'dark' : 'light';
  html.setAttribute('data-theme', next);
  e.currentTarget.textContent = next === 'light' ? '☾' : '☀';
});
document.getElementById('shareBtn')?.addEventListener('click', async () => {
  const u = new URL(location.href);
  u.searchParams.set('tick', String(Math.floor(state.tick)));
  if (state.followSlot !== null) u.searchParams.set('follow', String(state.followSlot));
  else u.searchParams.delete('follow');
  try {
    await navigator.clipboard.writeText(u.toString());
    showToast('Enlace copiado al portapapeles');
  } catch {
    showToast('Enlace listo en la barra de dirección');
  }
});
btnAutoCut.addEventListener('click', () => {
  state.autoCut = !state.autoCut;
  if (!state.autoCut && meta) applyCutY(meta.max_y + 1);
  updateCamModeUi();
});
document.querySelectorAll('.spd').forEach(b => {
  b.addEventListener('click', () => {
    state.speed = parseFloat(b.dataset.speed);
    document.querySelectorAll('.spd').forEach(x => x.classList.toggle('active', x === b));
  });
});
scrubber.addEventListener('input', () => { state.tick = Number(scrubber.value); });

ycutSlider.addEventListener('input', () => {
  if (!wasm || !meta) return;
  state.autoCut = false;
  updateCamModeUi();
  applyCutY(Number(ycutSlider.value));
});
document.getElementById('btnYcutReset').addEventListener('click', () => {
  if (!wasm || !meta) return;
  state.autoCut = false;
  updateCamModeUi();
  applyCutY(meta.max_y + 1);
});

btnViewMode?.addEventListener('click', () => {
  if (state.camMode !== 'orbit') setCamMode('orbit');
  state.topDown = !state.topDown;
  state.camPitch = state.topDown ? 1.50 : 0.58;
  btnViewMode.textContent = state.topDown ? '2D Top' : '3D View';
  btnViewMode.classList.toggle('active', state.topDown);
});
btnMobs?.addEventListener('click', () => {
  state.showMobs = !state.showMobs;
  btnMobs.classList.toggle('active', state.showMobs);
});
recentSelect?.addEventListener('change', () => {
  const id = recentSelect.value;
  if (id) loadReplayById(id, true);
});
btnTrails.addEventListener('click', () => {
  state.showTrails = !state.showTrails;
  btnTrails.classList.toggle('active', state.showTrails);
});
btnBorder.addEventListener('click', () => {
  state.showBorder = !state.showBorder;
  btnBorder.classList.toggle('active', state.showBorder);
});
document.getElementById('btnUnfollow').addEventListener('click', () => {
  state.followSlot = null;
  if (state.camMode === 'pov') setCamMode('orbit');
  updateRosterHighlights();
});
document.getElementById('btnResetCam').addEventListener('click', () => {
  state.followSlot = null;
  state.camMode = 'orbit';
  updateRosterHighlights();
  state.camTarget = [0, meta ? state.surfaceBaseY : 70, 0];
  state.camDist = meta ? Math.max(45, meta.half_size * 1.15) : 75;
  state.camYaw = 0.65; state.camPitch = 0.58; state.topDown = false;
  if (btnViewMode) { btnViewMode.textContent = '3D View'; btnViewMode.classList.remove('active'); }
  if (meta) applyCutY(state.defaultCutY);
  updateCamModeUi();
});

async function loadReplayUrl(url) {
  setStatus(`Loading ${url}…`);
  try {
    const r = await fetch(url);
    if (!r.ok) {
      setStatus(`Could not fetch ${url} (${r.status})`);
      return;
    }
    loadReplayArrayBuffer(await r.arrayBuffer(), url);
  } catch (err) {
    setStatus(`Load error: ${err.message}`);
  }
}
btnDemoOverworld?.addEventListener('click', () => loadReplayUrl('./demo.bcreplay'));
btnDemoNether?.addEventListener('click', () => loadReplayUrl('./nether.bcreplay'));
btnDemoLive20?.addEventListener('click', () => loadReplayUrl('./live_20bots.bcreplay'));

document.getElementById('fileInput').addEventListener('change', async e => {
  const f = e.target.files?.[0];
  if (f) loadReplayArrayBuffer(await f.arrayBuffer(), f.name);
});
document.getElementById('jarInput').addEventListener('change', async e => {
  const f = e.target.files?.[0];
  if (!f) return;
  await install263Textures(f);
});

const dropOverlay = document.getElementById('dropOverlay');
window.addEventListener('dragover', e => { e.preventDefault(); dropOverlay.hidden = false; });
window.addEventListener('dragleave', e => { if (e.target === dropOverlay) dropOverlay.hidden = true; });
window.addEventListener('drop', async e => {
  e.preventDefault();
  dropOverlay.hidden = true;
  const f = e.dataTransfer?.files?.[0];
  if (!f) return;
  if (f.name.endsWith('.jar')) await install263Textures(f);
  else loadReplayArrayBuffer(await f.arrayBuffer(), f.name);
});

async function install263Textures(file = null) {
  try {
    texBadgeText.textContent = '26.3 Tex…';
    const bmp = await texPack.loadBlockAtlas(baseAtlasRgba, {
      file,
      onStatus: msg => { texBadge.title = msg; },
    });
    if (atlasTex) gl.deleteTexture(atlasTex);
    atlasTex = makeAtlasTex(gl, bmp);
    bmp.close();
    itemRequested.clear();
    texPack.itemCache.clear();
    armorRequested.clear();
    texPack.armorCache.clear();
    state.lastLoadoutKey = '';
    state.lastProfileKey = '';
    state.lastTeamsKey = '';
    prefetchReplayItems();
    texPack.getHeartSprites().then(h => { if (h) heartSprites = h; });
    texPack.getFireTextures().then(ft => {
      if (!ft) return;
      if (ft.fire0) {
        if (fireTex0) gl.deleteTexture(fireTex0);
        fireTex0 = makeNearestTex(gl, ft.fire0.bitmap);
        fireTex0Frames = ft.fire0.frames;
        ft.fire0.bitmap.close();
      }
      if (ft.fire1) {
        if (fireTex1) gl.deleteTexture(fireTex1);
        fireTex1 = makeNearestTex(gl, ft.fire1.bitmap);
        fireTex1Frames = ft.fire1.frames;
        ft.fire1.bitmap.close();
      }
    });
    texPack.getBorderTexture().then(bmp => {
      if (!bmp) return;
      if (borderTex) gl.deleteTexture(borderTex);
      const t = makeNearestTex(gl, bmp);
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.generateMipmap(gl.TEXTURE_2D);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.REPEAT);
      const aniso = gl.getExtension('EXT_texture_filter_anisotropic');
      if (aniso) gl.texParameterf(gl.TEXTURE_2D, aniso.TEXTURE_MAX_ANISOTROPY_EXT, 8);
      borderTex = t;
      bmp.close();
    });
    texBadgeText.textContent = '26.3 Tex ✓';
    texBadge.classList.add('active');
  } catch (err) {
    console.warn('26.3 texture fetch failed (using bundled CC0 atlas):', err);
    texBadgeText.textContent = 'CC0 Tex';
    texBadge.title = 'Click to load a local Minecraft 26.3 .jar';
  }
}

// --- Main render loop ---
let prevNow = performance.now();
let fpsFrames = 0, fpsLast = prevNow, fpsVal = 0;

function frame(now) {
  requestAnimationFrame(frame);
  const dt = Math.min(0.1, (now - prevNow) / 1000);
  prevNow = now;

  fpsFrames++;
  if (now - fpsLast >= 500) {
    fpsVal = Math.round((fpsFrames * 1000) / (now - fpsLast));
    fpsFrames = 0; fpsLast = now;
  }

  resize();

  if (state.keys.size > 0) {
    if (state.camMode === 'fly') {
      // Minecraft Spectator Free-Fly: WASD moves straight along 3D look vector (dives into caves!), E/Shift up/down
      const spd = state.flySpeed * dt;
      const cosP = Math.cos(state.camPitch);
      const fx = -Math.sin(state.camYaw) * cosP;
      const fy = -Math.sin(state.camPitch);
      const fz = -Math.cos(state.camYaw) * cosP;
      const rx = Math.cos(state.camYaw), rz = -Math.sin(state.camYaw);
      if (state.keys.has('KeyW')) { state.flyPos[0] += fx * spd; state.flyPos[1] += fy * spd; state.flyPos[2] += fz * spd; }
      if (state.keys.has('KeyS')) { state.flyPos[0] -= fx * spd; state.flyPos[1] -= fy * spd; state.flyPos[2] -= fz * spd; }
      if (state.keys.has('KeyD')) { state.flyPos[0] += rx * spd; state.flyPos[2] += rz * spd; }
      if (state.keys.has('KeyA')) { state.flyPos[0] -= rx * spd; state.flyPos[2] -= rz * spd; }
      if (state.keys.has('KeyE')) { state.flyPos[1] += spd; }
      if (state.keys.has('KeyQ') || state.keys.has('ShiftLeft') || state.keys.has('ShiftRight')) { state.flyPos[1] -= spd; }
    } else if (state.camMode === 'orbit') {
      const spd = Math.max(12, state.camDist * 0.65) * dt;
      const fx = -Math.sin(state.camYaw), fz = -Math.cos(state.camYaw);
      const rx = Math.cos(state.camYaw), rz = -Math.sin(state.camYaw);
      let moved = false;
      if (state.keys.has('KeyW')) { state.camTarget[0] += fx * spd; state.camTarget[2] += fz * spd; moved = true; }
      if (state.keys.has('KeyS')) { state.camTarget[0] -= fx * spd; state.camTarget[2] -= fz * spd; moved = true; }
      if (state.keys.has('KeyD')) { state.camTarget[0] += rx * spd; state.camTarget[2] += rz * spd; moved = true; }
      if (state.keys.has('KeyA')) { state.camTarget[0] -= rx * spd; state.camTarget[2] -= rz * spd; moved = true; }
      if (state.keys.has('KeyE')) { state.camTarget[1] += spd; moved = true; }
      if (state.keys.has('KeyQ')) { state.camTarget[1] -= spd; moved = true; }
      if (moved && state.followSlot != null) { state.followSlot = null; updateRosterHighlights(); }
    }
  }

  if (meta && state.playing) {
    const endTick = state.stopTick || meta.duration_ticks;
    state.tick += dt * 20 * state.speed;
    if (state.tick >= endTick) {
      if (state.loop) {
        state.tick = 0;
      } else {
        state.tick = endTick;
        state.playing = false;
        btnPlay.textContent = '▶';
      }
    }
    scrubber.value = String(Math.floor(state.tick));
  }

  if (wasm && meta) {
    const intTick = Math.floor(state.tick);
    if (intTick !== state.lastSeekTick) {
      wasm.seek_tick(intTick);
      state.lastSeekTick = intTick;
    }
    if (wasm.dirty_count() > 0) pumpDirtyMeshes(24);
    if ((meta.half_size || 0) > 256 && now - state.lastEvictMs > 750) {
      state.lastEvictMs = now;
      const [camCx, camCz] = currentCameraChunk();
      evictFarSections(camCx, camCz, 22);
    }
    timeNowEl.textContent = fmtTicks(state.tick);
  }

  // Sample players (19 floats per player: pos/rot/flags/hp/abs/held/offhand/4x armor/swing/hurt/block/speed)
  const players = [];
  const playerBySlot = new Map();
  let followedPlayer = null;
  if (wasm && meta) {
    const pCount = wasm.sample_poses(state.tick);
    const pArr = new Float32Array(wasm.memory.buffer, wasm.poses_ptr(), pCount * POSE_FLOATS);
    let alive = 0;
    for (let i = 0; i < pCount; i++) {
      const o = i * POSE_FLOATS;
      const slot = Math.round(pArr[o]);
      const flags = Math.round(pArr[o + 6]);
      const pDim = (flags & FLAG_DIM_MASK) >> FLAG_DIM_SHIFT;
      const hp = pArr[o + 7];
      const abs = pArr[o + 8];
      const held = Math.round(pArr[o + 9]);
      const offhand = Math.round(pArr[o + 10]);
      const armor = [
        Math.round(pArr[o + 11]),
        Math.round(pArr[o + 12]),
        Math.round(pArr[o + 13]),
        Math.round(pArr[o + 14]),
      ];
      const swingProg = pArr[o + 15];
      const hurtProg = pArr[o + 16];
      const blockProg = pArr[o + 17];
      const speed = pArr[o + 18];
      const isAlive = (flags & FLAG_ALIVE) !== 0 && (flags & FLAG_SPECTATOR) === 0;
      if (isAlive) alive++;
      const rInfo = meta.roster.find(r => r.slot === slot) || { name: `#${slot}`, color: '#38bdf8' };
      const p = {
        slot, dim: pDim, x: pArr[o + 1], y: pArr[o + 2], z: pArr[o + 3],
        yaw: pArr[o + 4], pitch: pArr[o + 5], flags, hp, abs,
        held, offhand, armor, swingProg, hurtProg, blockProg, speed,
        name: rInfo.name, color: rInfo.color, alive: isAlive,
      };
      players.push(p);
      playerBySlot.set(slot, p);

      // Update roster HP, hearts, live dimension badge & held-item mini-icon
      const hpEl = document.getElementById(`php-${slot}`);
      if (hpEl) {
        hpEl.textContent = isAlive ? `${(hp / 2).toFixed(1)}♥` : '☠';
        hpEl.classList.toggle('dead', !isAlive);
        hpEl.closest('.replay-player')?.classList.toggle('dead', !isAlive);
      }
      if (state.dimsMask > 1) {
        const dimEl = document.getElementById(`pdim-${slot}`);
        if (dimEl) {
          const dName = DIM_NAMES[pDim] || 'overworld';
          if (dimEl.dataset.dim !== dName) {
            dimEl.dataset.dim = dName;
            dimEl.textContent = DIM_LABELS[pDim] || 'OW';
          }
        }
      }
      const heartsEl = document.getElementById(`phearts-${slot}`);
      if (heartsEl) {
        const hKey = isAlive ? String(Math.round(hp)) : 'dead';
        if (heartsEl.dataset.h !== hKey) {
          heartsEl.dataset.h = hKey;
          heartsEl.innerHTML = isAlive ? heartsHtml(hp) : heartsHtml(0);
        }
      }
      const itemImg = document.getElementById(`pitem-${slot}`);
      if (itemImg) {
        const heldName = held ? meta.items?.[held] : '';
        const url = heldName ? itemUrls.get(heldName) : null;
        if (isAlive && url) {
          if (itemImg.src !== url) itemImg.src = url;
          itemImg.title = prettyItemName(heldName);
          itemImg.hidden = false;
        } else {
          itemImg.hidden = true;
        }
      }

      if (state.followSlot === slot) {
        followedPlayer = p;
        // Auto-follow portal transitions across Overworld / Nether / End!
        if (state.dimsMask > 1 && p.dim !== state.activeDim) {
          state.camTarget[0] = p.x;
          state.camTarget[1] = p.y + 1.25;
          state.camTarget[2] = p.z;
          switchDimension(p.dim);
        } else {
          const lerp = Math.min(1, dt * 12);
          state.camTarget[0] += (p.x - state.camTarget[0]) * lerp;
          state.camTarget[1] += (p.y + 1.25 - state.camTarget[1]) * lerp;
          state.camTarget[2] += (p.z - state.camTarget[2]) * lerp;
        }
      }
    }
    aliveCountEl.textContent = String(alive);
    if (totalCountEl) totalCountEl.textContent = String(meta.roster.length);
    updateLoadoutHud(followedPlayer);
    updatePovHealthHud(followedPlayer);
    if (followedPlayer) updatePlayerProfile(followedPlayer);
    syncActivityFeed(Math.floor(state.tick));
    updateTeamsLoadouts(players, now);

    // Smart Auto Y-Cut: only slice when the followed player actually has solid rock/netherrack
    // overhead (real voxel ceiling probe in WASM — zero false slices in valleys, rivers, or oceans!).
    if (state.autoCut && followedPlayer && state.camMode === 'orbit') {
      const underRoof = typeof wasm.has_ceiling === 'function'
        ? wasm.has_ceiling(followedPlayer.x, followedPlayer.y, followedPlayer.z) === 1
        : followedPlayer.y < state.surfaceBaseY - 4;
      if (activeDimName() === 'nether' && meta.mode !== 'pve') {
        applyCutY(Math.min(state.defaultCutY, Math.round(followedPlayer.y) + 9));
      } else if (underRoof) {
        applyCutY(Math.round(followedPlayer.y) + 2);
      } else {
        applyCutY(meta.max_y + 1);
      }
    }
  }

  // Camera (Orbit | Minecraft Spectator Free-Fly | 1st-Person POV)
  let eye, lookTarget, fovDeg = 58;
  const povSlot = (state.camMode === 'pov' && followedPlayer) ? followedPlayer.slot : -1;
  if (state.camMode === 'pov' && followedPlayer) {
    const sneak = (followedPlayer.flags & FLAG_SNEAKING) !== 0 ? 0.22 : 0;
    const yawRad = (-followedPlayer.yaw * Math.PI) / 180;
    const pitchRad = (followedPlayer.pitch * Math.PI) / 180;
    const cp = Math.cos(pitchRad);
    eye = [followedPlayer.x, followedPlayer.y + 1.62 - sneak, followedPlayer.z];
    lookTarget = [
      eye[0] + Math.sin(yawRad) * cp,
      eye[1] - Math.sin(pitchRad),
      eye[2] + Math.cos(yawRad) * cp,
    ];
    fovDeg = 76; // crisp Minecraft first-person FOV
  } else if (state.camMode === 'fly') {
    const cosP = Math.cos(state.camPitch);
    eye = state.flyPos;
    lookTarget = [
      eye[0] - Math.sin(state.camYaw) * cosP,
      eye[1] - Math.sin(state.camPitch),
      eye[2] - Math.cos(state.camYaw) * cosP,
    ];
    fovDeg = 68;
  } else {
    eye = getOrbitEye();
    lookTarget = state.camTarget;
  }
  const aspect = glCanvas.width / Math.max(1, glCanvas.height);
  const proj = mat4Perspective((fovDeg * Math.PI) / 180, aspect, 0.1, (meta?.half_size || 0) > 256 ? 2400 : 900);
  const view = mat4LookAt(eye, lookTarget, [0, 1, 0]);
  const vp = mat4Mul(proj, view);

  const theme = getDimensionTheme();
  gl.viewport(0, 0, glCanvas.width, glCanvas.height);
  gl.clearColor(theme.clear[0], theme.clear[1], theme.clear[2], 1.0);
  gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
  gl.enable(gl.DEPTH_TEST);
  gl.enable(gl.CULL_FACE);

  // 1) Opaque + Cutout terrain pass (Minecraft 26.3 atlas!)
  if (atlasTex) {
    gl.useProgram(terrainProg);
    gl.uniformMatrix4fv(uTerrain.vp, false, vp);
    gl.uniform3fv(uTerrain.cam, eye);
    gl.uniform3f(uTerrain.fogColor, theme.fog[0], theme.fog[1], theme.fog[2]);
    gl.uniform3f(uTerrain.ambientTint, theme.ambient[0], theme.ambient[1], theme.ambient[2]);
    gl.uniform1f(uTerrain.fogStart, theme.fogStart);
    gl.uniform1f(uTerrain.fogEnd, theme.fogEnd);
    gl.uniform1i(uTerrain.cutout, 1);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, atlasTex);
    gl.uniform1i(uTerrain.atlas, 0);
    gl.disable(gl.BLEND);
    gl.depthMask(true);
    for (const m of sectionMeshes.values()) {
      if (!m.opCount) continue;
      gl.bindVertexArray(m.opVao);
      gl.drawElements(gl.TRIANGLES, m.opCount, gl.UNSIGNED_INT, 0);
    }
  }

  // 2) Skinned 3D Players + 3D Vanilla Armor + 3D Held Items + PvP Animations
  const armorAndFallbackVerts = [];
  const itemDrawCalls = []; // [{ tex, verts, alpha, flash }]
  const fire0Verts = [];
  const fire1Verts = [];
  const fireAnimTick = Math.floor(now * 0.02);
  const swingPhase = state.tick * 0.34;
  const NO_FLASH = [0, 0, 0, 0];

  for (const p of players) {
    if (p.slot === povSlot) continue;
    if (state.dimsMask > 1 && p.dim !== state.activeDim) continue;
    const base = [p.x, p.y, p.z];
    const yawRad = (-p.yaw * Math.PI) / 180;
    const hurtGlow = p.hurtProg > 0 ? Math.sin(p.hurtProg * Math.PI) : 0;
    const blockGlow = p.blockProg > 0 ? Math.sin(p.blockProg * Math.PI) : 0;
    const hurtFlash = hurtGlow > 0.01 ? [1.0, 0.16, 0.12, hurtGlow * 0.56] : NO_FLASH;
    const shieldFlash = blockGlow > 0.01 ? [1.0, 0.96, 0.72, blockGlow * 0.55] : hurtFlash;
    const hurtTilt = hurtGlow * 0.22;
    const headPitchRad = (p.pitch * Math.PI) / 180 - hurtTilt;
    const alpha = p.alive ? 1.0 : 0.38;
    const sneak = (p.flags & FLAG_SNEAKING) !== 0 ? 0.16 : 0;
    const moveAmp = p.alive ? Math.min(1.15, Math.max(0.0, p.speed / 4.2)) : 0;
    const legSwing = Math.sin(swingPhase + p.slot * 1.7) * 0.58 * moveAmp;
    const armSwing = -legSwing * 0.65;

    const heldNm = p.held ? meta?.items?.[p.held] : '';
    const offNm = p.offhand ? meta?.items?.[p.offhand] : '';
    const heldKind = itemHoldKind(heldNm);
    const offKind = itemHoldKind(offNm);
    const usingItem = (p.flags & FLAG_USING_ITEM) !== 0;
    const usingOffhand = (p.flags & FLAG_USING_OFFHAND) !== 0;
    const mainBlocking = usingItem && !usingOffhand && heldKind === 'shield';
    const offBlocking = usingItem && usingOffhand && offKind === 'shield';
    const drawingBow = usingItem && !usingOffhand && (heldKind === 'bow' || heldKind === 'crossbow');
    const eatingMain = usingItem && !usingOffhand && heldKind === 'item';
    const eatingOff = usingItem && usingOffhand && offKind === 'item';

    // Crisp vanilla melee swing arc (raises high then whips downward!)
    const swingArc = p.swingProg > 0 ? Math.sin(p.swingProg * Math.PI) : 0;
    const meleeSwingDelta = -swingArc * 1.50;
    const blockRecoil = blockGlow * 0.28;

    const isRanged = heldKind === 'bow' || heldKind === 'crossbow';
    let rArmPitch = isRanged
      ? (drawingBow ? -1.46 : -1.30)
      : mainBlocking
      ? -0.96 + blockRecoil
      : eatingMain
      ? -1.16 + Math.sin(state.tick * 1.35) * 0.14
      : heldKind === 'handheld'
      ? armSwing * 0.45 - 0.34 + meleeSwingDelta
      : armSwing - (p.held ? 0.30 : 0) + meleeSwingDelta;

    let lArmPitch = offBlocking
      ? -0.96 + blockRecoil
      : drawingBow
      ? -1.24
      : eatingOff
      ? -1.16 + Math.sin(state.tick * 1.35) * 0.14
      : offKind === 'shield'
      ? -0.45
      : -armSwing * 0.5 - (p.offhand ? 0.38 : 0);

    const sk = skinStore.get(p.name);
    if (sk?.tex) {
      const sv = [];
      // Head (8x8x8) + Hat outer layer (8.6x8.6x8.6)
      pushSkinPart(sv, base, yawRad, [0, 1.50 - sneak, 0], headPitchRad, [0, 0.25, 0], [0.50, 0.50, 0.50], 0, 0, 8, 8, 8);
      pushSkinPart(sv, base, yawRad, [0, 1.50 - sneak, 0], headPitchRad, [0, 0.25, 0], [0.54, 0.54, 0.54], 32, 0, 8, 8, 8);
      // Torso (8x12x4)
      pushSkinPart(sv, base, yawRad, [0, 1.12 - sneak, 0], -hurtTilt * 0.5, [0, 0, 0], [0.50, 0.75, 0.25], 16, 16, 8, 12, 4);
      // Right Arm (-X in MC facing +Z) & Left Arm (+X)
      pushSkinPart(sv, base, yawRad, [-0.375, 1.44 - sneak, 0], rArmPitch, [0, -0.31, 0], [0.25, 0.75, 0.25], 40, 16, 4, 12, 4);
      pushSkinPart(sv, base, yawRad, [0.375, 1.44 - sneak, 0], lArmPitch, [0, -0.31, 0], [0.25, 0.75, 0.25], 32, 48, 4, 12, 4);
      // Right Leg (-X) & Left Leg (+X)
      pushSkinPart(sv, base, yawRad, [-0.125, 0.75 - sneak, 0], legSwing, [0, -0.375, 0], [0.25, 0.75, 0.25], 0, 16, 4, 12, 4);
      pushSkinPart(sv, base, yawRad, [0.125, 0.75 - sneak, 0], -legSwing, [0, -0.375, 0], [0.25, 0.75, 0.25], 16, 48, 4, 12, 4);

      gl.useProgram(entTexProg);
      gl.uniformMatrix4fv(uEntTex.vp, false, vp);
      gl.uniform1f(uEntTex.alpha, alpha);
      gl.uniform4fv(uEntTex.flash, hurtFlash);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, sk.tex);
      gl.uniform1i(uEntTex.tex, 0);
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
      gl.disable(gl.CULL_FACE);
      gl.bindVertexArray(entVao);
      gl.bindBuffer(gl.ARRAY_BUFFER, entVbo);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(sv), gl.DYNAMIC_DRAW);
      gl.drawArrays(gl.TRIANGLES, 0, sv.length / 6);
      gl.enable(gl.CULL_FACE);
    } else {
      // Fallback team-colored mannequin while skin loads
      const rgb = hurtGlow > 0.05 ? [1.0, 0.22, 0.18] : hexToRgb01(p.color);
      pushSolidPart(armorAndFallbackVerts, base, yawRad, [0, 1.50 - sneak, 0], headPitchRad, [0, 0.25, 0], [0.50, 0.50, 0.50], [0.94, 0.78, 0.66], alpha);
      pushSolidPart(armorAndFallbackVerts, base, yawRad, [0, 1.12 - sneak, 0], -hurtTilt * 0.5, [0, 0, 0], [0.50, 0.75, 0.25], rgb, alpha);
      pushSolidPart(armorAndFallbackVerts, base, yawRad, [-0.125, 0.75 - sneak, 0], legSwing, [0, -0.375, 0], [0.24, 0.75, 0.24], [rgb[0]*0.55, rgb[1]*0.55, rgb[2]*0.55], alpha);
      pushSolidPart(armorAndFallbackVerts, base, yawRad, [0.125, 0.75 - sneak, 0], -legSwing, [0, -0.375, 0], [0.24, 0.75, 0.24], [rgb[0]*0.55, rgb[1]*0.55, rgb[2]*0.55], alpha);
    }

    // 3D Vanilla-Textured Equipped Armor (real 26.3 humanoid / humanoid_leggings PNGs!)
    if (p.alive) {
      const headNm = meta?.items?.[p.armor[0]];
      const chestNm = meta?.items?.[p.armor[1]];
      const legsNm = meta?.items?.[p.armor[2]];
      const feetNm = meta?.items?.[p.armor[3]];

      const queueArmor = (mat, layer, buildFn, fallbackFn) => {
        if (!mat) return;
        requestArmorTexture(mat, layer);
        const atex = armorGlTex.get(`${mat}:${layer}`);
        if (atex) {
          const av = [];
          buildFn(av);
          itemDrawCalls.push({ tex: atex, verts: av, alpha: 1.0, flash: hurtFlash });
        } else {
          fallbackFn();
        }
      };

      if (headNm) {
        const mat = armorMaterialName(headNm);
        queueArmor(
          mat,
          'humanoid',
          av => pushSkinPart(av, base, yawRad, [0, 1.50 - sneak, 0], headPitchRad, [0, 0.25, 0], [0.60, 0.60, 0.60], 0, 0, 8, 8, 8, 64, 32, false),
          () => {
            const c = armorTierRgb(headNm);
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [0, 1.50 - sneak, 0], headPitchRad, [0, 0.44, 0], [0.58, 0.16, 0.58], c, 1.0);
          }
        );
      }
      if (chestNm) {
        const mat = armorMaterialName(chestNm);
        queueArmor(
          mat,
          'humanoid',
          av => {
            pushSkinPart(av, base, yawRad, [0, 1.12 - sneak, 0], -hurtTilt * 0.5, [0, 0, 0], [0.60, 0.84, 0.36], 16, 16, 8, 12, 4, 64, 32, false);
            pushSkinPart(av, base, yawRad, [-0.375, 1.44 - sneak, 0], rArmPitch, [0, -0.31, 0], [0.35, 0.84, 0.35], 40, 16, 4, 12, 4, 64, 32, false);
            pushSkinPart(av, base, yawRad, [0.375, 1.44 - sneak, 0], lArmPitch, [0, -0.31, 0], [0.35, 0.84, 0.35], 40, 16, 4, 12, 4, 64, 32, true);
          },
          () => {
            const c = armorTierRgb(chestNm);
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [0, 1.14 - sneak, 0], -hurtTilt * 0.5, [0, 0, 0], [0.57, 0.72, 0.33], c, 1.0);
          }
        );
      }
      if (legsNm) {
        const mat = armorMaterialName(legsNm);
        queueArmor(
          mat,
          'leggings',
          av => {
            // Waist belt + both legs (inner armor layer, inflation smaller than chestplate & boots)
            pushSkinPart(av, base, yawRad, [0, 1.12 - sneak, 0], -hurtTilt * 0.5, [0, 0, 0], [0.55, 0.79, 0.30], 16, 16, 8, 12, 4, 64, 32, false);
            pushSkinPart(av, base, yawRad, [-0.125, 0.75 - sneak, 0], legSwing, [0, -0.375, 0], [0.30, 0.79, 0.30], 0, 16, 4, 12, 4, 64, 32, false);
            pushSkinPart(av, base, yawRad, [0.125, 0.75 - sneak, 0], -legSwing, [0, -0.375, 0], [0.30, 0.79, 0.30], 0, 16, 4, 12, 4, 64, 32, true);
          },
          () => {
            const c = armorTierRgb(legsNm);
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [-0.125, 0.75 - sneak, 0], legSwing, [0, -0.22, 0], [0.29, 0.44, 0.29], c, 1.0);
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [0.125, 0.75 - sneak, 0], -legSwing, [0, -0.22, 0], [0.29, 0.44, 0.29], c, 1.0);
          }
        );
      }
      if (feetNm) {
        const mat = armorMaterialName(feetNm);
        queueArmor(
          mat,
          'humanoid',
          av => {
            pushSkinPart(av, base, yawRad, [-0.125, 0.75 - sneak, 0], legSwing, [0, -0.375, 0], [0.35, 0.83, 0.35], 0, 16, 4, 12, 4, 64, 32, false);
            pushSkinPart(av, base, yawRad, [0.125, 0.75 - sneak, 0], -legSwing, [0, -0.375, 0], [0.35, 0.83, 0.35], 0, 16, 4, 12, 4, 64, 32, true);
          },
          () => {
            const c = armorTierRgb(feetNm);
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [-0.125, 0.75 - sneak, 0], legSwing, [0, -0.60, 0], [0.31, 0.28, 0.32], c, 1.0);
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [0.125, 0.75 - sneak, 0], -legSwing, [0, -0.60, 0], [0.31, 0.28, 0.32], c, 1.0);
          }
        );
      }

      // Animated vanilla Minecraft fire flames if player is burning
      if ((p.flags & FLAG_ON_FIRE) !== 0) {
        pushEntityFire(fire0Verts, fire1Verts, base[0], base[1], base[2], 0.42, 1.35 - sneak * 0.25, fireAnimTick + p.slot * 3);
      }

      // 3D Main-Hand & Off-Hand Items (vanilla 3rd-person orientation + shield up/down + swing!)
      if (heldNm) {
        if (heldKind === 'shield') {
          requestArmorTexture('shield', 'shield');
          const stex = armorGlTex.get('shield:shield');
          if (stex) {
            const iv = [];
            pushHeldItem3D(iv, base, yawRad, [-0.375, 1.44 - sneak, 0], rArmPitch, 'shield', false, mainBlocking);
            itemDrawCalls.push({ tex: stex, verts: iv, alpha: 1.0, flash: shieldFlash });
          } else {
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [-0.375, 1.44 - sneak, 0], rArmPitch, [-0.14, -0.44, 0.16], [0.06, 0.68, 0.40], [0.64, 0.45, 0.24], 1.0);
          }
        } else {
          requestItemTexture(heldNm);
          const itex = itemGlTex.get(heldNm);
          if (itex) {
            const iv = [];
            pushHeldItem3D(iv, base, yawRad, [-0.375, 1.44 - sneak, 0], rArmPitch, heldKind, false, false);
            itemDrawCalls.push({ tex: itex, verts: iv, alpha: 1.0, flash: NO_FLASH });
          } else {
            const c = armorTierRgb(heldNm) || [0.85, 0.85, 0.88];
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [-0.375, 1.44 - sneak, 0], rArmPitch, [0, -0.58, 0.34], [0.06, 0.08, 0.62], c, 1.0);
          }
        }
      }
      if (offNm) {
        if (offKind === 'shield') {
          requestArmorTexture('shield', 'shield');
          const stex = armorGlTex.get('shield:shield');
          if (stex) {
            const iv = [];
            pushHeldItem3D(iv, base, yawRad, [0.375, 1.44 - sneak, 0], lArmPitch, 'shield', true, offBlocking);
            itemDrawCalls.push({ tex: stex, verts: iv, alpha: 1.0, flash: shieldFlash });
          } else {
            pushSolidPart(armorAndFallbackVerts, base, yawRad, [0.375, 1.44 - sneak, 0], lArmPitch, [0.14, -0.44, 0.16], [0.06, 0.68, 0.40], [0.64, 0.45, 0.24], 1.0);
          }
        } else {
          requestItemTexture(offNm);
          const itex = itemGlTex.get(offNm);
          if (itex) {
            const iv = [];
            pushHeldItem3D(iv, base, yawRad, [0.375, 1.44 - sneak, 0], lArmPitch, offKind, true, false);
            itemDrawCalls.push({ tex: itex, verts: iv, alpha: 1.0, flash: NO_FLASH });
          }
        }
      }
    }
  }


function mixRgb(a, b, t) {
  return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
}

function pushTexturedMobParts(tv, itemDrawCalls, m, def, texInfo, tick) {
  const isBaby = (m.flags & MOB_FLAG_BABY) !== 0;
  const sc = (def.scale || 1.0) * (isBaby ? 0.55 : 1.0);
  const tw = texInfo.w, th = texInfo.h;
  const base = [m.x, m.y, m.z];
  const yawRad = (-m.yaw * Math.PI) / 180;
  const phase = tick * 0.26 + (m.id % 17);
  const swing = Math.sin(phase) * 0.42;

  // Scaled pushSkinPart helper (world coordinates in blocks, UV in texels of tw x th)
  const T = (piv, pitch, off, sz, u, v, bw, bh, bd, mirror = false) => {
    pushSkinPart(
      tv,
      base,
      yawRad,
      [piv[0] * sc, piv[1] * sc, piv[2] * sc],
      pitch,
      [off[0] * sc, off[1] * sc, off[2] * sc],
      [sz[0] * sc, sz[1] * sc, sz[2] * sc],
      u, v, bw, bh, bd, tw, th, mirror
    );
  };

  const arch = def.arch;
  if (arch === 'piglin') {
    // Official Minecraft Piglin / Piglin Brute / Zombified Piglin 64x64 UV layout!
    // Head (10x8x8 @ 0,0), Snout (4x4x1 @ 31,1), Floppy Ears (1x5x4 @ 51,6 & 39,6)
    T([0, 1.50, 0], 0, [0, 0.25, 0], [0.625, 0.50, 0.50], 0, 0, 10, 8, 8);
    T([0, 1.50, 0], 0, [0, 0.14, 0.28], [0.25, 0.25, 0.08], 31, 1, 4, 4, 1);
    T([0, 1.50, 0], 0, [-0.34, 0.20, 0], [0.07, 0.31, 0.25], 39, 6, 1, 5, 4);
    T([0, 1.50, 0], 0, [0.34, 0.20, 0], [0.07, 0.31, 0.25], 51, 6, 1, 5, 4);
    // Torso (8x12x4 @ 16,16) + Jacket/Brute Vest overlay (16,32)
    T([0, 1.125, 0], 0, [0, 0, 0], [0.50, 0.75, 0.25], 16, 16, 8, 12, 4);
    T([0, 1.125, 0], 0, [0, 0, 0], [0.54, 0.79, 0.29], 16, 32, 8, 12, 4);
    // Right & Left Arms + Sleeves (golden bracer on Brute!)
    const rArmP = -0.35 + swing * 0.65;
    const lArmP = -0.15 - swing * 0.65;
    T([-0.375, 1.44, 0], rArmP, [0, -0.31, 0], [0.25, 0.75, 0.25], 40, 16, 4, 12, 4);
    T([-0.375, 1.44, 0], rArmP, [0, -0.31, 0], [0.28, 0.78, 0.28], 40, 32, 4, 12, 4);
    T([0.375, 1.44, 0], lArmP, [0, -0.31, 0], [0.25, 0.75, 0.25], 32, 48, 4, 12, 4);
    T([0.375, 1.44, 0], lArmP, [0, -0.31, 0], [0.28, 0.78, 0.28], 48, 48, 4, 12, 4);
    // Right & Left Legs + Pants overlays
    T([-0.125, 0.75, 0], swing, [0, -0.375, 0], [0.25, 0.75, 0.25], 0, 16, 4, 12, 4);
    T([-0.125, 0.75, 0], swing, [0, -0.375, 0], [0.28, 0.78, 0.28], 0, 32, 4, 12, 4);
    T([0.125, 0.75, 0], -swing, [0, -0.375, 0], [0.25, 0.75, 0.25], 16, 48, 4, 12, 4);
    T([0.125, 0.75, 0], -swing, [0, -0.375, 0], [0.28, 0.78, 0.28], 0, 48, 4, 12, 4);
    // Official 26.3 3D held weapon (golden_axe for Brute, golden_sword for Piglin)!
    if (def.weapon) {
      requestItemTexture(def.weapon);
      const wtex = itemGlTex.get(def.weapon);
      if (wtex) {
        const iv = [];
        pushHeldItem3D(iv, base, yawRad, [-0.375 * sc, 1.44 * sc, 0], rArmP, itemHoldKind(def.weapon), false, false);
        itemDrawCalls.push({ tex: wtex, verts: iv, alpha: 1.0, flash: NO_FLASH });
      }
    }
  } else if (arch === 'humanoid') {
    // Zombie / Husk (64x64)
    const armP = def.armsOut ? -1.42 : -0.25 + swing * 0.6;
    T([0, 1.50, 0], 0, [0, 0.25, 0], [0.50, 0.50, 0.50], 0, 0, 8, 8, 8);
    T([0, 1.125, 0], 0, [0, 0, 0], [0.50, 0.75, 0.25], 16, 16, 8, 12, 4);
    T([-0.375, 1.44, 0], armP, [0, -0.31, 0], [0.25, 0.75, 0.25], 40, 16, 4, 12, 4);
    T([0.375, 1.44, 0], def.armsOut ? -1.42 : -0.15 - swing * 0.6, [0, -0.31, 0], [0.25, 0.75, 0.25], 40, 16, 4, 12, 4, true);
    T([-0.125, 0.75, 0], swing, [0, -0.375, 0], [0.25, 0.75, 0.25], 0, 16, 4, 12, 4);
    T([0.125, 0.75, 0], -swing, [0, -0.375, 0], [0.25, 0.75, 0.25], 0, 16, 4, 12, 4, true);
  } else if (arch === 'skeleton') {
    // Skeleton / Wither Skeleton / Stray / Bogged (64x32)
    const tall = m.kind === 7 ? 1.20 : 1.0;
    const armP = def.weapon === 'bow' ? -1.35 : -0.35 + swing * 0.6;
    T([0, 1.50 * tall, 0], 0, [0, 0.25 * tall, 0], [0.50 * tall, 0.50 * tall, 0.50 * tall], 0, 0, 8, 8, 8);
    T([0, 1.125 * tall, 0], 0, [0, 0, 0], [0.50 * tall, 0.75 * tall, 0.25 * tall], 16, 16, 8, 12, 4);
    T([-0.32 * tall, 1.44 * tall, 0], armP, [0, -0.34 * tall, 0], [0.13 * tall, 0.75 * tall, 0.13 * tall], 40, 16, 2, 12, 2);
    T([0.32 * tall, 1.44 * tall, 0], def.weapon === 'bow' ? -1.25 : -0.20 - swing * 0.6, [0, -0.34 * tall, 0], [0.13 * tall, 0.75 * tall, 0.13 * tall], 40, 16, 2, 12, 2, true);
    T([-0.125 * tall, 0.75 * tall, 0], swing, [0, -0.375 * tall, 0], [0.13 * tall, 0.75 * tall, 0.13 * tall], 0, 16, 2, 12, 2);
    T([0.125 * tall, 0.75 * tall, 0], -swing, [0, -0.375 * tall, 0], [0.13 * tall, 0.75 * tall, 0.13 * tall], 0, 16, 2, 12, 2, true);
    if (def.weapon) {
      requestItemTexture(def.weapon);
      const wtex = itemGlTex.get(def.weapon);
      if (wtex) {
        const iv = [];
        pushHeldItem3D(iv, base, yawRad, [-0.32 * tall * sc, 1.44 * tall * sc, 0], armP, itemHoldKind(def.weapon), false, false);
        itemDrawCalls.push({ tex: wtex, verts: iv, alpha: 1.0, flash: NO_FLASH });
      }
    }
  } else if (arch === 'hoglin') {
    // Hoglin (128x64)
    T([0, 0.88, -0.06], 0, [0, 0, 0], [1.00, 0.86, 1.62], 1, 1, 16, 14, 26);
    T([0, 0.96, 0.92], 0.42, [0, 0, 0], [0.88, 0.38, 1.18], 61, 1, 14, 6, 19);
    T([0, 0.86, 1.24], 0, [-0.48, 0.10, 0], [0.13, 0.42, 0.13], 1, 13, 2, 11, 2);
    T([0, 0.86, 1.24], 0, [0.48, 0.10, 0], [0.13, 0.42, 0.13], 10, 13, 2, 11, 2);
    T([-0.34, 0.56, 0.52], swing, [0, -0.28, 0], [0.36, 0.62, 0.36], 66, 42, 6, 14, 6);
    T([0.34, 0.56, 0.52], -swing, [0, -0.28, 0], [0.36, 0.62, 0.36], 41, 42, 6, 14, 6);
    T([-0.32, 0.52, -0.58], -swing, [0, -0.26, 0], [0.30, 0.54, 0.30], 21, 45, 5, 11, 5);
    T([0.32, 0.52, -0.58], swing, [0, -0.26, 0], [0.30, 0.54, 0.30], 0, 45, 5, 11, 5);
  } else if (arch === 'magmacube') {
    // Magma Cube (64x64): core (0,16, 4,4,4) + stacked crust slices
    const hop = Math.abs(Math.sin(tick * 0.26 + m.id)) * 0.22;
    const stretch = hop * 0.35;
    T([0, 0.52 + hop, 0], 0, [0, 0, 0], [0.52, 0.52, 0.52], 0, 16, 4, 4, 4);
    T([0, 0.14 + hop * 0.4, 0], 0, [0, 0, 0], [0.96, 0.22, 0.96], 0, 24, 8, 2, 8);
    T([0, 0.38 + hop * 0.7 + stretch * 0.4, 0], 0, [0, 0, 0], [0.96, 0.24, 0.96], 0, 16, 8, 2, 8);
    T([0, 0.64 + hop + stretch * 0.8, 0], 0, [0, 0, 0], [0.96, 0.26, 0.96], 0, 0, 8, 2, 8);
    T([0, 0.88 + hop + stretch * 1.1, 0], 0, [0, 0, 0], [0.96, 0.22, 0.96], 0, 0, 8, 2, 8);
  } else if (arch === 'slime') {
    const hop = Math.abs(Math.sin(tick * 0.24 + m.id)) * 0.18;
    T([0, 0.48 + hop, 0], 0, [0, 0, 0], [0.62, 0.62, 0.62], 0, 16, 6, 6, 6);
    T([0, 0.48 + hop, 0], 0, [0, 0, 0], [0.92, 0.92, 0.92], 0, 0, 8, 8, 8);
  } else if (arch === 'blaze') {
    const bob = Math.sin(tick * 0.22 + m.id) * 0.14;
    T([0, 1.44 + bob, 0], 0, [0, 0, 0], [0.52, 0.52, 0.52], 0, 0, 8, 8, 8);
    for (let k = 0; k < 4; k++) {
      const a = tick * 0.16 + k * (Math.PI * 0.5);
      T([0, 1.12 + bob + Math.sin(a * 2) * 0.10, 0], 0, [Math.cos(a) * 0.56, 0, Math.sin(a) * 0.56], [0.13, 0.52, 0.13], 0, 16, 2, 8, 2);
    }
    for (let k = 0; k < 4; k++) {
      const a = -tick * 0.13 + k * (Math.PI * 0.5) + 0.4;
      T([0, 0.62 + bob + Math.cos(a * 2) * 0.08, 0], 0, [Math.cos(a) * 0.36, 0, Math.sin(a) * 0.36], [0.13, 0.48, 0.13], 0, 16, 2, 8, 2);
    }
  } else if (arch === 'ghast') {
    // 26.3 ghast.png is 128x64 (2x scale: 32x32x32 body @ 0,0)
    const bob = Math.sin(tick * 0.12 + m.id) * 0.22;
    const s2 = tw >= 128 ? 2 : 1;
    T([0, 2.2 + bob, 0], 0, [0, 0, 0], [3.6, 3.6, 3.6], 0, 0, 16 * s2, 16 * s2, 16 * s2);
    for (let k = 0; k < 6; k++) {
      const tx = ((k % 3) - 1) * 1.1;
      const tz = (Math.floor(k / 3) - 0.5) * 1.4;
      const sway = Math.sin(tick * 0.20 + k) * 0.25;
      T([tx, 0.45 + bob, tz], sway, [0, -0.75, 0], [0.28, 1.55, 0.28], 0, 0, 2 * s2, 10 * s2, 2 * s2);
    }
  } else if (arch === 'guardian') {
    const swish = Math.sin(tick * 0.35 + m.id) * 0.35;
    T([0, 0.55, 0], 0, [0, 0, 0], [0.85, 0.85, 0.85], 0, 0, 12, 12, 12);
    T([0, 0.55, -0.65], 0, [swish * 0.35, 0, 0], [0.32, 0.32, 0.62], 40, 0, 4, 4, 8);
    T([0, 0.55, -1.08], 0, [swish * 0.65, 0, 0], [0.12, 0.52, 0.44], 25, 19, 1, 9, 9);
  } else if (arch === 'warden') {
    // Warden (128x128)
    T([0, 2.38, 0], 0, [0, 0, 0], [1.00, 1.00, 0.62], 0, 32, 16, 16, 10);
    T([0, 2.74, 0], 0, [-0.62, 0.14, 0], [0.55, 0.65, 0.08], 58, 0, 16, 16, 0);
    T([0, 2.74, 0], 0, [0.62, 0.14, 0], [0.55, 0.65, 0.08], 58, 33, 16, 16, 0);
    T([0, 1.46, 0], 0, [0, 0, 0], [1.12, 1.30, 0.68], 0, 0, 18, 21, 11);
    T([-0.78, 1.98, 0], swing * 0.7, [0, -0.78, 0], [0.50, 1.72, 0.50], 44, 50, 8, 28, 8);
    T([0.78, 1.98, 0], -swing * 0.7, [0, -0.78, 0], [0.50, 1.72, 0.50], 0, 58, 8, 28, 8);
    T([-0.32, 0.82, 0], -swing * 0.6, [0, -0.41, 0], [0.38, 0.82, 0.38], 76, 48, 6, 13, 6);
    T([0.32, 0.82, 0], swing * 0.6, [0, -0.41, 0], [0.38, 0.82, 0.38], 76, 76, 6, 13, 6);
  } else if (arch === 'breeze') {
    const bob = Math.sin(tick * 0.28 + m.id) * 0.16;
    T([0, 1.38 + bob, 0], 0, [0, 0, 0], [0.52, 0.52, 0.52], 0, 0, 8, 8, 8);
    T([0, 0.80 + bob, 0], 0, [0, 0, 0], [0.22, 0.68, 0.22], 0, 17, 2, 8, 2);
  } else if (arch === 'enderman') {
    T([0, 2.55, 0], 0, [0, 0, 0], [0.50, 0.50, 0.50], 0, 0, 8, 8, 8);
    T([0, 1.92, 0], 0, [0, 0, 0], [0.50, 0.75, 0.25], 32, 16, 8, 12, 4);
    T([-0.34, 2.24, 0], swing * 0.5, [0, -0.75, 0], [0.13, 1.60, 0.13], 56, 0, 2, 30, 2);
    T([0.34, 2.24, 0], -swing * 0.5, [0, -0.75, 0], [0.13, 1.60, 0.13], 56, 0, 2, 30, 2, true);
    T([-0.14, 1.54, 0], -swing * 0.5, [0, -0.77, 0], [0.13, 1.54, 0.13], 56, 0, 2, 30, 2);
    T([0.14, 1.54, 0], swing * 0.5, [0, -0.77, 0], [0.13, 1.54, 0.13], 56, 0, 2, 30, 2, true);
  } else if (arch === 'golem') {
    // Iron Golem (128x128)
    T([0, 2.38, 0.12], 0, [0, 0, 0], [0.52, 0.62, 0.52], 0, 0, 8, 10, 8);
    T([0, 2.24, 0.42], 0, [0, 0, 0], [0.14, 0.24, 0.14], 24, 0, 2, 4, 2);
    T([0, 1.66, 0], 0, [0, 0, 0], [1.14, 0.76, 0.68], 0, 40, 18, 12, 11);
    T([0, 1.14, 0], 0, [0, 0, 0], [0.58, 0.34, 0.38], 0, 70, 9, 5, 6);
    T([-0.74, 1.96, 0], swing * 0.6, [0, -0.82, 0], [0.28, 1.72, 0.38], 60, 21, 4, 30, 6);
    T([0.74, 1.96, 0], -swing * 0.6, [0, -0.82, 0], [0.28, 1.72, 0.38], 60, 58, 4, 30, 6);
    T([-0.28, 0.98, 0], -swing * 0.5, [0, -0.49, 0], [0.36, 0.98, 0.32], 37, 0, 6, 16, 5);
    T([0.28, 0.98, 0], swing * 0.5, [0, -0.49, 0], [0.36, 0.98, 0.32], 60, 0, 6, 16, 5);
  } else if (arch === 'villager') {
    // Villager / Pillager / Vindicator / Evoker / Witch (64x64 or 64x128)
    T([0, 1.50, 0], 0, [0, 0.31, 0], [0.50, 0.62, 0.50], 0, 0, 8, 10, 8);
    T([0, 1.58, 0.30], 0, [0, 0, 0], [0.13, 0.25, 0.13], 24, 0, 2, 4, 2);
    T([0, 1.125, 0], 0, [0, 0, 0], [0.50, 0.75, 0.36], 16, 20, 8, 12, 6);
    const armP = def.weapon ? -0.45 + swing * 0.5 : -0.75;
    T([-0.375, 1.40, 0], armP, [0, -0.26, 0], [0.25, 0.55, 0.25], 44, 22, 4, 8, 4);
    T([0.375, 1.40, 0], def.weapon ? -0.25 : -0.75, [0, -0.26, 0], [0.25, 0.55, 0.25], 44, 22, 4, 8, 4, true);
    T([-0.125, 0.75, 0], swing, [0, -0.375, 0], [0.25, 0.75, 0.25], 0, 22, 4, 12, 4);
    T([0.125, 0.75, 0], -swing, [0, -0.375, 0], [0.25, 0.75, 0.25], 0, 22, 4, 12, 4, true);
    if (def.weapon) {
      requestItemTexture(def.weapon);
      const wtex = itemGlTex.get(def.weapon);
      if (wtex) {
        const iv = [];
        pushHeldItem3D(iv, base, yawRad, [-0.375 * sc, 1.40 * sc, 0], armP, itemHoldKind(def.weapon), false, false);
        itemDrawCalls.push({ tex: wtex, verts: iv, alpha: 1.0, flash: NO_FLASH });
      }
    }
  } else if (arch === 'creeper') {
    T([0, 1.46, 0], 0, [0, 0, 0], [0.50, 0.50, 0.50], 0, 0, 8, 8, 8);
    T([0, 0.85, 0], 0, [0, 0, 0], [0.50, 0.75, 0.25], 16, 16, 8, 12, 4);
    T([-0.14, 0.44, 0.18], swing, [0, -0.22, 0], [0.25, 0.44, 0.25], 0, 16, 4, 6, 4);
    T([0.14, 0.44, 0.18], -swing, [0, -0.22, 0], [0.25, 0.44, 0.25], 0, 16, 4, 6, 4);
    T([-0.14, 0.44, -0.18], -swing, [0, -0.22, 0], [0.25, 0.44, 0.25], 0, 16, 4, 6, 4);
    T([0.14, 0.44, -0.18], swing, [0, -0.22, 0], [0.25, 0.44, 0.25], 0, 16, 4, 6, 4);
  } else if (arch === 'spider') {
    T([0, 0.44, 0.44], 0, [0, 0, 0], [0.50, 0.50, 0.50], 32, 4, 8, 8, 8);
    T([0, 0.44, -0.02], 0, [0, 0, 0], [0.38, 0.38, 0.38], 0, 0, 6, 6, 6);
    T([0, 0.48, -0.58], 0, [0, 0, 0], [0.64, 0.50, 0.76], 0, 12, 10, 8, 12);
    for (let k = 0; k < 4; k++) {
      const lz = 0.22 - k * 0.22;
      const ls = (k % 2 === 0 ? swing : -swing) * 0.45;
      T([-0.36, 0.38, lz], ls, [-0.42, -0.14, 0], [0.85, 0.12, 0.12], 18, 0, 16, 2, 2);
      T([0.36, 0.38, lz], -ls, [0.42, -0.14, 0], [0.85, 0.12, 0.12], 18, 0, 16, 2, 2, true);
    }
  } else if (arch === 'shulker') {
    const peek = Math.max(0, Math.sin(tick * 0.12 + m.id)) * 0.30;
    T([0, 0.25, 0], 0, [0, 0, 0], [0.98, 0.50, 0.98], 0, 28, 16, 8, 16);
    T([0, 0.74 + peek, 0], 0, [0, 0, 0], [0.98, 0.52, 0.98], 0, 0, 16, 12, 16);
    T([0, 0.52 + peek * 0.5, 0], 0, [0, 0, 0], [0.38, 0.38, 0.38], 0, 52, 6, 6, 6);
  } else if (arch === 'dragon') {
    const flap = Math.sin(tick * 0.42 + m.id) * 0.52;
    T([0, 1.4, 0], 0, [0, 0, 0], [1.6, 1.2, 3.6], 0, 0, 24, 24, 64);
    T([0, 1.7, 2.2], -0.15, [0, 0, 0.4], [0.7, 0.7, 1.6], 192, 104, 10, 10, 10);
    T([0, 1.85, 3.3], 0, [0, 0, 0], [1.1, 0.9, 1.4], 112, 30, 16, 16, 16);
    T([0, 1.72, 4.15], 0, [0, 0, 0], [0.75, 0.48, 0.75], 176, 44, 12, 5, 16);
    T([0, 1.9, 0.4], 0, [-2.5, Math.sin(flap) * 1.1, 0], [4.2, 0.16, 2.2], 112, 88, 56, 8, 8);
    T([0, 1.9, 0.4], 0, [2.5, Math.sin(flap) * 1.1, 0], [4.2, 0.16, 2.2], 112, 88, 56, 8, 8, true);
    for (let k = 1; k <= 4; k++) {
      const wag = Math.sin(tick * 0.25 - k * 0.5) * 0.28 * k;
      T([0, 1.35, -1.8 - k * 0.95], 0, [wag, 0, 0], [0.65 - k * 0.08, 0.55 - k * 0.06, 0.85], 192, 104, 10, 10, 10);
    }
  } else {
    // Silverfish / Endermite / generic cube
    T([0, 0.35, 0], 0, [0, 0, 0], [0.55, 0.42, 0.85], 0, 0, 6, 4, 6);
  }
}

function pushMobSolidFallback(out, m, def, tick) {
  const isBaby = (m.flags & MOB_FLAG_BABY) !== 0;
  const isHurt = (m.flags & MOB_FLAG_HURT) !== 0;
  const sc = (def.scale || 1.0) * (isBaby ? 0.55 : 1.0);
  const hurt = isHurt ? 0.58 : 0.0;
  const col = (c) => (hurt > 0 ? mixRgb(c, [1.0, 0.20, 0.16], hurt) : c);
  const base = [m.x, m.y, m.z];
  const yawRad = (-m.yaw * Math.PI) / 180;
  const P = (piv, off, sz, rgb) => pushSolidPart(out, base, yawRad, [piv[0]*sc, piv[1]*sc, piv[2]*sc], 0, [off[0]*sc, off[1]*sc, off[2]*sc], [sz[0]*sc, sz[1]*sc, sz[2]*sc], rgb, 1.0);
  P([0, 1.65, 0], [0, 0, 0], [0.5, 0.5, 0.5], col(def.head));
  P([0, 1.12, 0], [0, 0, 0], [0.5, 0.74, 0.26], col(def.body));
  P([0, 0.38, 0], [0, 0, 0], [0.46, 0.74, 0.24], col(def.limb));
}

  // 2a-mobs) 10 Hz Interpolated 3D PvE Mobs with Official Minecraft 26.3 Textures!
  const activeMobs = [];
  if (state.showMobs && wasm && meta && typeof wasm.sample_mobs === 'function') {
    const mCount = wasm.sample_mobs(state.tick);
    if (mCount > 0) {
      const mArr = new Float32Array(wasm.memory.buffer, wasm.mobs_ptr(), mCount * MOB_FLOATS);
      const mobTexBatches = new Map(); // "texPath:hurt" -> { tex, flash, verts }
      const HURT_FLASH = [1.0, 0.18, 0.14, 0.52];
      for (let i = 0; i < mCount; i++) {
        const o = i * MOB_FLOATS;
        const m = {
          id: Math.round(mArr[o]),
          kind: Math.round(mArr[o + 1]),
          x: mArr[o + 2],
          y: mArr[o + 3],
          z: mArr[o + 4],
          yaw: mArr[o + 5],
          hp: mArr[o + 6],
          maxHp: Math.max(1, mArr[o + 7]),
          flags: Math.round(mArr[o + 8]),
        };
        activeMobs.push(m);
        const def = MOB_DEFS[m.kind] || MOB_DEFS[0];
        if (def.tex) requestMobTexture(def.tex);
        const texInfo = def.tex ? mobGlTex.get(def.tex) : null;
        if (texInfo && texInfo.tex) {
          const isHurt = (m.flags & MOB_FLAG_HURT) !== 0;
          const bKey = `${def.tex}:${isHurt ? 1 : 0}`;
          let batch = mobTexBatches.get(bKey);
          if (!batch) {
            batch = { tex: texInfo.tex, alpha: m.kind === 27 ? 0.85 : 1.0, flash: isHurt ? HURT_FLASH : NO_FLASH, verts: [] };
            mobTexBatches.set(bKey, batch);
          }
          pushTexturedMobParts(batch.verts, itemDrawCalls, m, def, texInfo, state.tick);
        } else {
          pushMobSolidFallback(armorAndFallbackVerts, m, def, state.tick);
        }
        if ((m.flags & MOB_FLAG_ON_FIRE) !== 0) {
          const isBaby = (m.flags & MOB_FLAG_BABY) !== 0;
          const mobH = (def.h || 1.8) * (isBaby ? 0.55 : 1.0);
          const halfW = Math.max(0.32, Math.min(1.15, mobH * 0.28));
          const flameH = Math.max(0.65, mobH * 0.80);
          pushEntityFire(fire0Verts, fire1Verts, m.x, m.y, m.z, halfW, flameH, fireAnimTick + (m.id % 31));
        }
      }
      for (const batch of mobTexBatches.values()) {
        if (batch.verts.length > 0) itemDrawCalls.push(batch);
      }
    }
  }
  if (fire0Verts.length > 0) {
    itemDrawCalls.push({ tex: fireTex0 || fallbackFireTex, verts: fire0Verts, alpha: 0.96, flash: NO_FLASH });
  }
  if (fire1Verts.length > 0) {
    itemDrawCalls.push({ tex: fireTex1 || fireTex0 || fallbackFireTex, verts: fire1Verts, alpha: 0.96, flash: NO_FLASH });
  }
  if (pveHudCard && !pveHudCard.hidden) {
    if (pveHudTime) pveHudTime.textContent = fmtTicks(state.tick);
    const isMatchNow = meta && (
      meta.mode === 'meetups' || meta.pve_meta?.kind === 'meetups'
      || meta.mode === 'uhc' || meta.pve_meta?.kind === 'uhc'
    );
    if (isMatchNow) {
      let aliveNow = 0;
      for (const p of players) {
        if ((p.flags & FLAG_ALIVE) && !(p.flags & FLAG_SPECTATOR)) aliveNow++;
      }
      if (pveHudScore) pveHudScore.textContent = `${aliveNow}/${meta.roster.length}`;
      const killsSoFar = (meta.deaths || []).filter(d => d.tick <= state.tick).length;
      if (pveHudGoal) pveHudGoal.textContent = String(killsSoFar);
    } else {
      if (pveHudMobs) pveHudMobs.textContent = String(activeMobs.length);
    }
  }

  // 2b) 20 Hz 3D Projectiles (arrows, spectral arrows, tridents, ender pearls, TNT, potions)
  if (wasm && meta && typeof wasm.sample_projectiles === 'function') {
    const prCount = wasm.sample_projectiles(state.tick);
    if (prCount > 0) {
      const prArr = new Float32Array(wasm.memory.buffer, wasm.projectiles_ptr(), prCount * PROJ_FLOATS);
      for (let i = 0; i < prCount; i++) {
        const o = i * PROJ_FLOATS;
        const kind = Math.round(prArr[o + 1]);
        const pos = [prArr[o + 2], prArr[o + 3], prArr[o + 4]];
        const yawRad = (-prArr[o + 5] * Math.PI) / 180;
        const pitchRad = (prArr[o + 6] * Math.PI) / 180;
        if (kind === PROJ_ARROW || kind === PROJ_SPECTRAL_ARROW) {
          const isSpec = kind === PROJ_SPECTRAL_ARROW;
          const shaftCol = isSpec ? [1.0, 0.88, 0.25] : [0.58, 0.40, 0.22];
          const tipCol = isSpec ? [1.0, 0.96, 0.55] : [0.76, 0.78, 0.82];
          pushSolidPart(armorAndFallbackVerts, pos, yawRad, [0, 0, 0], pitchRad, [0, 0, 0], [0.055, 0.055, 0.72], shaftCol, 1.0);
          pushSolidPart(armorAndFallbackVerts, pos, yawRad, [0, 0, 0], pitchRad, [0, 0, 0.38], [0.11, 0.11, 0.14], tipCol, 1.0);
          pushSolidPart(armorAndFallbackVerts, pos, yawRad, [0, 0, 0], pitchRad, [0, 0, -0.34], [0.18, 0.03, 0.16], [0.95, 0.96, 0.98], 0.95);
          pushSolidPart(armorAndFallbackVerts, pos, yawRad, [0, 0, 0], pitchRad, [0, 0, -0.34], [0.03, 0.18, 0.16], [0.95, 0.96, 0.98], 0.95);
        } else if (kind === PROJ_TRIDENT) {
          pushSolidPart(armorAndFallbackVerts, pos, yawRad, [0, 0, 0], pitchRad, [0, 0, 0], [0.08, 0.08, 1.25], [0.22, 0.78, 0.74], 1.0);
          pushSolidPart(armorAndFallbackVerts, pos, yawRad, [0, 0, 0], pitchRad, [0, 0, 0.58], [0.34, 0.08, 0.10], [0.55, 0.96, 0.92], 1.0);
        } else if (kind === PROJ_ENDER_PEARL) {
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0, 0], [0.26, 0.26, 0.26], [0.06, 0.45, 0.42], 0.95);
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0, 0], [0.14, 0.14, 0.14], [0.56, 0.98, 0.85], 1.0);
        } else if (kind === PROJ_PRIMED_TNT) {
          const flashWhite = Math.floor(state.tick / 3) % 2 === 0;
          const c = flashWhite ? [0.98, 0.98, 0.98] : [0.85, 0.18, 0.12];
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0.49, 0], [0.98, 0.98, 0.98], c, 1.0);
        } else if (kind === PROJ_SPLASH_POTION) {
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0, 0], [0.24, 0.28, 0.24], [0.85, 0.24, 0.92], 0.90);
        } else if (kind === PROJ_WIND_CHARGE) {
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0, 0], [0.32, 0.32, 0.32], [0.82, 0.95, 1.0], 0.85);
        } else if (kind === PROJ_FIREBALL || kind === PROJ_SMALL_FIREBALL) {
          const sz = kind === PROJ_FIREBALL ? 0.52 : 0.26;
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0, 0], [sz, sz, sz], [1.0, 0.45, 0.08], 0.95);
        } else if (kind === PROJ_SHULKER_BULLET || kind === PROJ_DRAGON_FIREBALL) {
          const col = kind === PROJ_DRAGON_FIREBALL ? [0.88, 0.22, 0.96] : [0.95, 0.92, 0.86];
          const sz = kind === PROJ_DRAGON_FIREBALL ? 0.58 : 0.28;
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0, 0], [sz, sz, sz], col, 0.95);
        } else {
          // Snowball, egg, fishing bobber
          const c = kind === PROJ_FISHING_BOBBER ? [0.92, 0.22, 0.20] : [0.95, 0.97, 1.0];
          pushSolidPart(armorAndFallbackVerts, pos, 0, [0, 0, 0], 0, [0, 0, 0], [0.20, 0.20, 0.20], c, 1.0);
        }
      }
    }
  }

  // 2c) 3D PvP Hit / Crit / Shield-Block Impact Sparks
  if (meta?.hits?.length) {
    for (const h of meta.hits) {
      const age = state.tick - h.tick;
      if (age < 0 || age > 9) continue;
      const v = playerBySlot.get(h.victim);
      if (!v || (state.dimsMask > 1 && v.dim !== state.activeDim)) continue;
      const frac = age / 9;
      const alpha = (1 - frac) * 0.95;
      const spread = 0.22 + frac * 0.95;
      const col = h.blocked
        ? [0.62, 0.94, 1.0]
        : h.crit
        ? [1.0, 0.86, 0.22]
        : [1.0, 0.34, 0.26];
      const count = h.blocked || h.crit ? 8 : 5;
      const cy = v.y + (h.blocked ? 1.15 : 1.25);
      for (let k = 0; k < count; k++) {
        const ang = (k / count) * Math.PI * 2 + h.tick * 0.7;
        const sx = v.x + Math.cos(ang) * spread;
        const sy = cy + Math.sin(ang * 1.7 + 0.5) * (spread * 0.55) - frac * 0.25;
        const sz = v.z + Math.sin(ang) * spread;
        const szCube = (1 - frac * 0.55) * (h.crit ? 0.13 : 0.10);
        pushSolidPart(armorAndFallbackVerts, [sx, sy, sz], 0, [0, 0, 0], 0, [0, 0, 0], [szCube, szCube, szCube], col, alpha);
      }
    }
  }

  // Draw solid 3D projectiles, hit sparks, and fallback armor boxes
  if (armorAndFallbackVerts.length > 0) {
    gl.useProgram(solidProg);
    gl.uniformMatrix4fv(uSolid.vp, false, vp);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.bindVertexArray(dynVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, dynVbo);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(armorAndFallbackVerts), gl.DYNAMIC_DRAW);
    gl.drawArrays(gl.TRIANGLES, 0, armorAndFallbackVerts.length / 7);
  }

  // Draw 3D textured armor, shields & held items
  if (itemDrawCalls.length > 0) {
    gl.useProgram(entTexProg);
    gl.uniformMatrix4fv(uEntTex.vp, false, vp);
    gl.disable(gl.CULL_FACE);
    gl.bindVertexArray(entVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, entVbo);
    for (const dc of itemDrawCalls) {
      gl.uniform1f(uEntTex.alpha, dc.alpha);
      gl.uniform4fv(uEntTex.flash, dc.flash || NO_FLASH);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, dc.tex);
      gl.uniform1i(uEntTex.tex, 0);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(dc.verts), gl.DYNAMIC_DRAW);
      gl.drawArrays(gl.TRIANGLES, 0, dc.verts.length / 6);
    }
    gl.enable(gl.CULL_FACE);
  }

  // 3) 3D player movement trails
  if (state.showTrails && wasm && meta) {
    gl.useProgram(solidProg);
    gl.uniformMatrix4fv(uSolid.vp, false, vp);
    gl.bindVertexArray(dynVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, dynVbo);
    const tTick = Math.floor(state.tick);
    for (const p of players) {
      if (!p.alive || (state.dimsMask > 1 && p.dim !== state.activeDim)) continue;
      const n = wasm.build_trail(p.slot, tTick, 200);
      if (n < 2) continue;
      const pts = new Float32Array(wasm.memory.buffer, wasm.trail_ptr(), n * 3);
      const [r, g, b] = hexToRgb01(p.color);
      const lineData = new Float32Array(n * 7);
      for (let i = 0; i < n; i++) {
        lineData[i * 7 + 0] = pts[i * 3 + 0];
        lineData[i * 7 + 1] = pts[i * 3 + 1];
        lineData[i * 7 + 2] = pts[i * 3 + 2];
        lineData[i * 7 + 3] = r;
        lineData[i * 7 + 4] = g;
        lineData[i * 7 + 5] = b;
        lineData[i * 7 + 6] = 0.25 + 0.75 * (i / (n - 1));
      }
      gl.bufferData(gl.ARRAY_BUFFER, lineData, gl.DYNAMIC_DRAW);
      gl.drawArrays(gl.LINE_STRIP, 0, n);
    }
  }

  // 4) Translucent terrain pass (water, ice, glass) — MUST re-bind atlasTex after Pass 2 bound entity skins/items!
  if (atlasTex) {
    gl.useProgram(terrainProg);
    gl.uniformMatrix4fv(uTerrain.vp, false, vp);
    gl.uniform3fv(uTerrain.cam, eye);
    gl.uniform3f(uTerrain.fogColor, theme.fog[0], theme.fog[1], theme.fog[2]);
    gl.uniform3f(uTerrain.ambientTint, theme.ambient[0], theme.ambient[1], theme.ambient[2]);
    gl.uniform1f(uTerrain.fogStart, theme.fogStart);
    gl.uniform1f(uTerrain.fogEnd, theme.fogEnd);
    gl.uniform1i(uTerrain.cutout, 0);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, atlasTex);
    gl.uniform1i(uTerrain.atlas, 0);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.disable(gl.CULL_FACE);
    gl.depthMask(false);
    for (const m of sectionMeshes.values()) {
      if (!m.trCount) continue;
      gl.bindVertexArray(m.trVao);
      gl.drawElements(gl.TRIANGLES, m.trCount, gl.UNSIGNED_INT, 0);
    }
    gl.enable(gl.CULL_FACE);
  }

  // 5) World border walls (vanilla 26.3 scrolling forcefield.png!) + recent death beams
  const fxVerts = [];
  let borderInfo = null;
  if (state.showBorder && wasm && meta) {
    const bPtr = wasm.sample_border(state.tick);
    const bArr = new Float32Array(wasm.memory.buffer, bPtr, 3);
    const bcx = bArr[0], bcz = bArr[1], bsz = bArr[2];
    const bNextPtr = wasm.sample_border(Math.min(meta.duration_ticks, state.tick + 10));
    const bNextSz = new Float32Array(wasm.memory.buffer, bNextPtr, 3)[2];
    const shrinking = bNextSz < bsz - 0.02;
    const expanding = bNextSz > bsz + 0.02;
    borderInfo = [bcx, bcz, bsz, shrinking];
    if (
      pveHudCard && !pveHudCard.hidden && pveHudMobs
      && (meta.mode === 'meetups' || meta.pve_meta?.kind === 'meetups' || meta.mode === 'uhc' || meta.pve_meta?.kind === 'uhc')
    ) {
      pveHudMobs.textContent = `±${Math.round(bsz / 2)}m`;
    }
    if (borderTex) {
      const tint = shrinking
        ? [1.0, 0.22, 0.18, 0.92]
        : expanding
        ? [0.26, 1.0, 0.48, 0.92]
        : [0.16, 0.68, 1.0, 0.92];
      const bv = [];
      const scrollV = (now * 0.00055) % 1.0;
      pushBorderWallsTextured(bv, bcx, bcz, bsz, meta.min_y, meta.max_y, scrollV);
      gl.useProgram(entTexProg);
      gl.uniformMatrix4fv(uEntTex.vp, false, vp);
      gl.uniform1f(uEntTex.alpha, 0.38);
      gl.uniform4fv(uEntTex.flash, tint);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, borderTex);
      gl.uniform1i(uEntTex.tex, 0);
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
      gl.disable(gl.CULL_FACE);
      gl.depthMask(false);
      gl.bindVertexArray(entVao);
      gl.bindBuffer(gl.ARRAY_BUFFER, entVbo);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(bv), gl.DYNAMIC_DRAW);
      gl.drawArrays(gl.TRIANGLES, 0, bv.length / 6);
      gl.enable(gl.CULL_FACE);
    } else {
      pushBorderWalls(fxVerts, bcx, bcz, bsz, meta.min_y, meta.max_y);
    }
  }
  if (meta) {
    for (const d of meta.deaths) {
      if (state.dimsMask > 1 && (d.dim ?? 0) !== state.activeDim) continue;
      if (state.tick >= d.tick && state.tick <= d.tick + 120) {
        const fade = 1 - (state.tick - d.tick) / 120;
        pushSolidPart(fxVerts, [d.x, d.y + 18, d.z], 0, [0, 0, 0], 0, [0, 0, 0], [0.7, 36, 0.7], [1.0, 0.2, 0.2], 0.45 * fade);
      }
    }
  }
  if (fxVerts.length > 0) {
    gl.useProgram(solidProg);
    gl.uniformMatrix4fv(uSolid.vp, false, vp);
    gl.disable(gl.CULL_FACE);
    gl.depthMask(false);
    gl.bindVertexArray(dynVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, dynVbo);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(fxVerts), gl.DYNAMIC_DRAW);
    gl.drawArrays(gl.TRIANGLES, 0, fxVerts.length / 7);
    gl.enable(gl.CULL_FACE);
  }
  gl.depthMask(true);

  // 6) 2D Canvas Nameplate Overlay (Minecraft 26.3 red/gold heart row on top + skin face & nickname)
  const cw = overlayCanvas.clientWidth, ch = overlayCanvas.clientHeight;
  octx.clearRect(0, 0, cw, ch);
  octx.font = '600 11px Inter, system-ui, sans-serif';
  octx.textAlign = 'left';
  for (const p of players) {
    if (!p.alive || p.slot === povSlot || (state.dimsMask > 1 && p.dim !== state.activeDim)) continue;
    const pr = projectPoint(vp, p.x, p.y + 2.38, p.z, cw, ch);
    if (!pr || pr.depth > 220) continue;
    const label = p.name;
    const sk = skinStore.get(p.name);
    const hasHead = Boolean(sk?.img);
    const tw = octx.measureText(label).width + (hasHead ? 28 : 14);
    const bx = pr.sx - tw * 0.5;
    const by = pr.sy - 20;

    // Official Minecraft 9x9 red hearts (+ golden absorption hearts) right on top of the nickname
    const hpHalves = Math.max(0, Math.round(p.hp));
    const absHalves = Math.max(0, Math.round(p.abs));
    const absHearts = Math.ceil(absHalves / 2);
    const totalHearts = 10 + absHearts;
    const hSize = pr.depth < 24 ? 9 : 8;
    const hStep = hSize - 1;
    const hRowW = totalHearts * hStep + 1;
    const hx0 = Math.round(pr.sx - hRowW * 0.5);
    const hy0 = Math.round(by - hSize - 5);

    // Subtle dark pill behind hearts so they pop cleanly over sky, sand, or water
    octx.fillStyle = 'rgba(13, 18, 26, 0.72)';
    octx.beginPath();
    octx.roundRect(hx0 - 3, hy0 - 2, hRowW + 6, hSize + 4, 4);
    octx.fill();

    octx.imageSmoothingEnabled = false;
    for (let i = 0; i < 10; i++) {
      const x = hx0 + i * hStep;
      const rem = hpHalves - i * 2;
      if (heartSprites) {
        octx.drawImage(heartSprites.container, x, hy0, hSize, hSize);
        if (rem >= 2) {
          octx.drawImage(heartSprites.full, x, hy0, hSize, hSize);
        } else if (rem === 1 && heartSprites.half) {
          octx.drawImage(heartSprites.half, x, hy0, hSize, hSize);
        }
      } else {
        octx.fillStyle = rem >= 2 ? '#ef4444' : rem === 1 ? '#f87171' : '#334155';
        octx.fillRect(x + 1, hy0 + 1, hSize - 2, hSize - 2);
      }
    }
    for (let i = 0; i < absHearts; i++) {
      const x = hx0 + (10 + i) * hStep;
      const rem = absHalves - i * 2;
      if (heartSprites && heartSprites.absorbingFull) {
        octx.drawImage(heartSprites.container, x, hy0, hSize, hSize);
        if (rem >= 2) {
          octx.drawImage(heartSprites.absorbingFull, x, hy0, hSize, hSize);
        } else if (rem === 1 && heartSprites.absorbingHalf) {
          octx.drawImage(heartSprites.absorbingHalf, x, hy0, hSize, hSize);
        }
      } else {
        octx.fillStyle = '#facc15';
        octx.fillRect(x + 1, hy0 + 1, hSize - 2, hSize - 2);
      }
    }

    // Nickname pill
    octx.fillStyle = 'rgba(13, 18, 26, 0.80)';
    octx.beginPath();
    octx.roundRect(bx, by, tw, 20, 5);
    octx.fill();
    octx.strokeStyle = p.color;
    octx.lineWidth = 1.4;
    octx.stroke();
    if (hasHead) {
      octx.imageSmoothingEnabled = false;
      octx.drawImage(sk.img, 8, 8, 8, 8, bx + 4, by + 3, 14, 14);
      octx.drawImage(sk.img, 40, 8, 8, 8, bx + 4, by + 3, 14, 14);
    }
    octx.fillStyle = '#f8fafc';
    octx.fillText(label, bx + (hasHead ? 22 : 7), by + 14);
  }

  // 6b) 2D Floating Mob Name + HP Bars (bosses always within 70b; regular mobs injured or <28b)
  if (activeMobs.length > 0) {
    octx.font = '600 10px Inter, system-ui, sans-serif';
    octx.textAlign = 'center';
    for (const m of activeMobs) {
      const def = MOB_DEFS[m.kind] || MOB_DEFS[0];
      const isBoss = Boolean(def.boss);
      const injured = m.hp < m.maxHp;
      const pr = projectPoint(vp, m.x, m.y + (def.h || 1.9) + 0.35, m.z, cw, ch);
      if (!pr) continue;
      if (!isBoss && !injured && pr.depth > 26) continue;
      if (pr.depth > (isBoss ? 90 : 48)) continue;
      const barW = isBoss ? 58 : 38;
      const barH = isBoss ? 5 : 4;
      const bx = pr.sx - barW * 0.5;
      const by = pr.sy - 8;
      const frac = Math.max(0, Math.min(1, m.hp / m.maxHp));
      // Subtle pill + name for bosses or close/injured mobs
      if (isBoss || pr.depth < 22) {
        const lbl = def.name;
        const tw = octx.measureText(lbl).width + 10;
        octx.fillStyle = isBoss ? 'rgba(42, 12, 22, 0.82)' : 'rgba(13, 18, 26, 0.72)';
        octx.beginPath();
        octx.roundRect(pr.sx - tw * 0.5, by - 16, tw, 14, 4);
        octx.fill();
        octx.fillStyle = isBoss ? '#fde047' : '#e2e8f0';
        octx.fillText(lbl, pr.sx, by - 5.5);
      }
      octx.fillStyle = 'rgba(13, 18, 26, 0.78)';
      octx.fillRect(bx - 1, by - 1, barW + 2, barH + 2);
      octx.fillStyle = isBoss ? '#f43f5e' : frac > 0.5 ? '#ef4444' : '#f97316';
      octx.fillRect(bx, by, barW * frac, barH);
    }
    octx.textAlign = 'left';
  }

  // 7) Top-Right Live 2D Minimap (real terrain + border + 20 players + camera position & FOV cone!)
  renderMinimap(eye, lookTarget, fovDeg, aspect, players, borderInfo);

  perfStatsEl.textContent = `${fpsVal} FPS · ${sectionMeshes.size} sec`;
}

// --- Boot WASM + Instant CC0 Atlas + Async Official 26.3 Texture Upgrade ---
async function boot() {
  const res = await fetch('./beichen_replay_wasm.wasm?v=20261204');
  if (!res.ok) throw new Error(`Missing beichen_replay_wasm.wasm (${res.status})`);
  const { instance } = await WebAssembly.instantiateStreaming(res, {});
  wasm = instance.exports;

  // Instant fallback CC0 atlas while official 26.3 textures load from IndexedDB/Mojang
  const aw = wasm.atlas_width(), ah = wasm.atlas_height();
  const aPtr = wasm.atlas_rgba_ptr();
  baseAtlasRgba = new Uint8Array(wasm.memory.buffer, aPtr, aw * ah * 4).slice();
  atlasTex = makeAtlasTex(gl, baseAtlasRgba, aw, ah);

  setStatus('WASM listo — cargando replay y texturas 26.3…');
  requestAnimationFrame(frame);

  // Kick off official 26.3 texture load in parallel with replay load
  install263Textures(null);

  const params = new URLSearchParams(location.search);
  const runId = params.get('id');
  const replayUrl = params.get('replay');
  const recentPromise = fetchRecentReplays();
  if (runId) {
    await loadReplayById(runId, false);
    await recentPromise;
    if (recentSelect && [...recentSelect.options].some(o => o.value === runId)) {
      recentSelect.value = runId;
    }
  } else if (replayUrl) {
    try {
      const parsed = new URL(replayUrl, location.href);
      if (
        parsed.origin !== location.origin ||
        (parsed.protocol !== 'http:' && parsed.protocol !== 'https:')
      ) {
        setStatus('URL de replay bloqueada (solo mismo origen permitido)');
      } else {
        const r = await fetch(parsed.href);
        if (r.ok) await loadReplayArrayBuffer(await r.arrayBuffer(), parsed.pathname);
        else setStatus('Suelta cualquier archivo .bcreplay o pulsa "Abrir .bcreplay"');
      }
    } catch {
      setStatus('Suelta cualquier archivo .bcreplay o pulsa "Abrir .bcreplay"');
    }
  } else {
    const recent = await recentPromise;
    if (recent.length > 0) {
      await loadReplayById(recent[0].run_id, false);
    } else {
      setStatus('Suelta cualquier archivo .bcreplay o pulsa "Abrir .bcreplay"');
    }
  }
}

boot().catch(err => {
  console.error(err);
  setStatus(`Boot error: ${err.message}`);
});
