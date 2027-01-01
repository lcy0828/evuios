// EvuiOS Zero-Dependency WebGL2 GLB 2.0 PBR Automotive Showroom Viewer
// Loads real high-precision Tesla Model Y Juniper & Model 3 Highland .glb meshes offline,
// renders dual-lobe Cook-Torrance GGX clearcoat PBR, Fresnel alpha-blended tinted glass
// revealing the real 3D interior, live wrap PNG projection, wheel finish switching,
// and seamless infinite dark/light studio cyclorama — 100% offline, 60fps on Tesla AMD GPU.
(() => {
'use strict';

// ------------------------------------------------ Math Helpers

const clamp = (v, lo, hi) => (v < lo ? lo : v > hi ? hi : v);
const lerp = (a, b, t) => a + (b - a) * t;

function mat4Perspective(fovRad, aspect, near, far) {
  const f = 1 / Math.tan(fovRad * 0.5);
  const nf = 1 / (near - far);
  return new Float32Array([
    f / aspect, 0, 0, 0,
    0, f, 0, 0,
    0, 0, (far + near) * nf, -1,
    0, 0, 2 * far * near * nf, 0,
  ]);
}

function mat4LookAt(eye, target, up) {
  let zx = eye[0] - target[0], zy = eye[1] - target[1], zz = eye[2] - target[2];
  let zl = Math.hypot(zx, zy, zz) || 1;
  zx /= zl; zy /= zl; zz /= zl;
  let xx = up[1] * zz - up[2] * zy, xy = up[2] * zx - up[0] * zz, xz = up[0] * zy - up[1] * zx;
  let xl = Math.hypot(xx, xy, xz) || 1;
  xx /= xl; xy /= xl; xz /= xl;
  const yx = zy * xz - zz * xy, yy = zz * xx - zx * xz, yz = zx * xy - zy * xx;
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
    for (let r = 0; r < 4; r++) {
      out[c * 4 + r] =
        a[0 * 4 + r] * b[c * 4 + 0] +
        a[1 * 4 + r] * b[c * 4 + 1] +
        a[2 * 4 + r] * b[c * 4 + 2] +
        a[3 * 4 + r] * b[c * 4 + 3];
    }
  }
  return out;
}

function hexToLinearRgb(hex) {
  const m = String(hex || '#d8dde6').trim().match(/^#?([0-9a-f]{6})$/i);
  const v = m ? parseInt(m[1], 16) : 0xd8dde6;
  const srgb = [((v >> 16) & 255) / 255, ((v >> 8) & 255) / 255, (v & 255) / 255];
  return srgb.map((c) => Math.pow(c, 2.2));
}

// ------------------------------------------------ Model Catalog & Material Mapping

const BODY_SPECS = {
  model_y: { label: 'Model Y 焕新版', url: '/models/model_y.glb', isY: 1 },
  model_3: { label: 'Model 3 焕新版', url: '/models/model_3.glb', isY: 0 },
};

const MAT_SLOTS = {
  paint:        0,
  glass_smoked: 1,
  trim_satin:   2,
  light_front:  3,
  light_rear:   4,
  tire:         5,
  rim:          6,
  caliper:      7,
  floor:        8,
  chrome:       9,
  interior:     11,
  glass_clear:  12,
  trim_gloss:   13,
  amber:        14,
};

const WHEEL_STYLE_ID = {
  uberturbine: 0, // 枪灰运动 (Satin dark gunmetal)
  arachnid:    1, // 熏黑暗夜 (Gloss stealth black)
  aero:        2, // 钛灰双色 (Machined titanium graphite)
  sport:       3, // 亮银拉丝 (Forged bright silver)
};

// In-memory decoded GLB cache so Model Y <-> Model 3 switching is 0ms instant
const GLB_CACHE = new Map();

// ------------------------------------------------ Minimal Zero-Dependency GLB 2.0 Parser

const TYPE_NUM_COMPS = { SCALAR: 1, VEC2: 2, VEC3: 3, VEC4: 4 };
const COMP_BYTE_SIZE = { 5120: 1, 5121: 1, 5122: 2, 5123: 2, 5125: 4, 5126: 4 };

function readAccessor(gltf, binBuf, binOff, accIdx) {
  const acc = gltf.accessors[accIdx];
  const bv = gltf.bufferViews[acc.bufferView];
  const comps = TYPE_NUM_COMPS[acc.type] || 1;
  const elemBytes = COMP_BYTE_SIZE[acc.componentType] || 4;
  const byteOffset = binOff + (bv.byteOffset || 0) + (acc.byteOffset || 0);
  const stride = bv.byteStride || comps * elemBytes;
  const count = acc.count;
  const dv = new DataView(binBuf);

  if (acc.componentType === 5126) {
    if (stride === comps * 4 && (byteOffset % 4 === 0)) {
      return new Float32Array(binBuf, byteOffset, count * comps);
    }
    const out = new Float32Array(count * comps);
    for (let i = 0; i < count; i++) {
      const base = byteOffset + i * stride;
      for (let c = 0; c < comps; c++) out[i * comps + c] = dv.getFloat32(base + c * 4, true);
    }
    return out;
  }
  if (acc.componentType === 5123) {
    if (stride === comps * 2 && (byteOffset % 2 === 0)) {
      return new Uint16Array(binBuf, byteOffset, count * comps);
    }
    const out = new Uint16Array(count * comps);
    for (let i = 0; i < count; i++) {
      const base = byteOffset + i * stride;
      for (let c = 0; c < comps; c++) out[i * comps + c] = dv.getUint16(base + c * 2, true);
    }
    return out;
  }
  if (acc.componentType === 5125) {
    if (stride === comps * 4 && (byteOffset % 4 === 0)) {
      return new Uint32Array(binBuf, byteOffset, count * comps);
    }
    const out = new Uint32Array(count * comps);
    for (let i = 0; i < count; i++) {
      const base = byteOffset + i * stride;
      for (let c = 0; c < comps; c++) out[i * comps + c] = dv.getUint32(base + c * 4, true);
    }
    return out;
  }
  throw new Error(`Unsupported GLB accessor componentType ${acc.componentType}`);
}

function parseGlb(buffer) {
  const dv = new DataView(buffer);
  const magic = dv.getUint32(0, true);
  if (magic !== 0x46546c67) throw new Error('Invalid GLB magic header');
  const jsonLen = dv.getUint32(12, true);
  const jsonType = dv.getUint32(16, true);
  if (jsonType !== 0x4e4f534a) throw new Error('Missing GLB JSON chunk');
  const jsonText = new TextDecoder('utf-8').decode(new Uint8Array(buffer, 20, jsonLen));
  const gltf = JSON.parse(jsonText);

  const binChunkStart = 20 + jsonLen;
  const binType = dv.getUint32(binChunkStart + 4, true);
  if (binType !== 0x004e4942) throw new Error('Missing GLB BIN chunk');
  const binOff = binChunkStart + 8;

  const opaque = [];
  const transparent = [];
  const materials = gltf.materials || [];

  for (const mesh of gltf.meshes || []) {
    for (const prim of mesh.primitives || []) {
      if (prim.mode !== undefined && prim.mode !== 4) continue;
      const pos = readAccessor(gltf, buffer, binOff, prim.attributes.POSITION);
      const nrm = prim.attributes.NORMAL !== undefined
        ? readAccessor(gltf, buffer, binOff, prim.attributes.NORMAL)
        : new Float32Array(pos.length);
      const uv = prim.attributes.TEXCOORD_0 !== undefined
        ? readAccessor(gltf, buffer, binOff, prim.attributes.TEXCOORD_0)
        : new Float32Array((pos.length / 3) * 2);
      const idx = prim.indices !== undefined
        ? readAccessor(gltf, buffer, binOff, prim.indices)
        : null;
      const matName = (materials[prim.material]?.name || 'trim_satin').toLowerCase();
      const matId = MAT_SLOTS[matName] ?? MAT_SLOTS.trim_satin;
      const entry = { pos, nrm, uv, idx, matId };
      if (matId === MAT_SLOTS.glass_smoked || matId === MAT_SLOTS.glass_clear) {
        transparent.push(entry);
      } else {
        opaque.push(entry);
      }
    }
  }
  return { opaque, transparent };
}

async function fetchGlbParsed(url) {
  if (GLB_CACHE.has(url)) return GLB_CACHE.get(url);
  const promise = (async () => {
    const resp = await fetch(url);
    if (!resp.ok) throw new Error(`HTTP ${resp.status} loading ${url}`);
    const buf = await resp.arrayBuffer();
    return parseGlb(buf);
  })();
  GLB_CACHE.set(url, promise);
  try {
    return await promise;
  } catch (e) {
    GLB_CACHE.delete(url);
    throw e;
  }
}

function uploadPrimitiveToGl(gl, prim) {
  const vCount = prim.pos.length / 3;
  const stride = 8; // pos(3) + nrm(3) + uv(2)
  const interleaved = new Float32Array(vCount * stride);
  for (let i = 0; i < vCount; i++) {
    const o = i * stride;
    interleaved[o + 0] = prim.pos[i * 3 + 0];
    interleaved[o + 1] = prim.pos[i * 3 + 1];
    interleaved[o + 2] = prim.pos[i * 3 + 2];
    interleaved[o + 3] = prim.nrm[i * 3 + 0];
    interleaved[o + 4] = prim.nrm[i * 3 + 1];
    interleaved[o + 5] = prim.nrm[i * 3 + 2];
    interleaved[o + 6] = prim.uv[i * 2 + 0];
    interleaved[o + 7] = prim.uv[i * 2 + 1];
  }
  const vao = gl.createVertexArray();
  gl.bindVertexArray(vao);
  const vbo = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
  gl.bufferData(gl.ARRAY_BUFFER, interleaved, gl.STATIC_DRAW);

  const bp = stride * 4;
  gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 3, gl.FLOAT, false, bp, 0);
  gl.enableVertexAttribArray(1); gl.vertexAttribPointer(1, 3, gl.FLOAT, false, bp, 12);
  gl.enableVertexAttribArray(2); gl.vertexAttribPointer(2, 2, gl.FLOAT, false, bp, 24);

  let ebo = null, count = vCount, type = 0;
  if (prim.idx) {
    ebo = gl.createBuffer();
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, ebo);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, prim.idx, gl.STATIC_DRAW);
    count = prim.idx.length;
    type = prim.idx instanceof Uint32Array ? gl.UNSIGNED_INT : gl.UNSIGNED_SHORT;
  }
  gl.bindVertexArray(null);
  return { vao, vbo, ebo, count, type, matId: prim.matId };
}

function buildFloorMesh(gl) {
  const segs = 64, r = 16.0;
  const pos = [0, 0, 0];
  const nrm = [0, 1, 0];
  const uv = [0, 0];
  const idx = [];
  for (let i = 0; i <= segs; i++) {
    const a = (i / segs) * Math.PI * 2;
    const ca = Math.cos(a), sa = Math.sin(a);
    pos.push(ca * r, 0, sa * r);
    nrm.push(0, 1, 0);
    uv.push(ca, sa);
  }
  for (let i = 0; i < segs; i++) idx.push(0, i + 2, i + 1);
  return uploadPrimitiveToGl(gl, {
    pos: new Float32Array(pos),
    nrm: new Float32Array(nrm),
    uv: new Float32Array(uv),
    idx: new Uint16Array(idx),
    matId: MAT_SLOTS.floor,
  });
}

function disposeDrawList(gl, list) {
  for (const item of list || []) {
    gl.deleteVertexArray(item.vao);
    gl.deleteBuffer(item.vbo);
    if (item.ebo) gl.deleteBuffer(item.ebo);
  }
}

// ------------------------------------------------ PBR Clearcoat Studio Shaders (GLSL ES 3.00)

const VS_SRC = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNrm;
layout(location = 2) in vec2 aUv;

uniform mat4 uViewProj;

out vec3 vWorldPos;
out vec3 vWorldNrm;
out vec2 vUv;

void main() {
  vWorldPos = aPos;
  vWorldNrm = normalize(aNrm);
  vUv = aUv;
  gl_Position = uViewProj * vec4(aPos, 1.0);
}
`;

const FS_SRC = `#version 300 es
precision highp float;

in vec3 vWorldPos;
in vec3 vWorldNrm;
in vec2 vUv;

uniform vec3 uCamPos;
uniform vec3 uPaintColor;
uniform float uPaintMetallic;
uniform float uPaintRoughness;
uniform float uClearcoat;
uniform float uLightTheme;
uniform float uIsModelY;
uniform float uWheelStyle;
uniform float uHasWrap;
uniform float uWrapMode;
uniform vec4 uHoodXform;
uniform vec3 uHoodFlags;
uniform vec4 uLeftXform;
uniform vec3 uLeftFlags;
uniform vec4 uRightXform;
uniform vec3 uRightFlags;
uniform vec4 uTrunkXform;
uniform vec3 uTrunkFlags;
uniform int uMatId;
uniform sampler2D uWrapTex;

out vec4 fragColor;

const float PI = 3.14159265359;

// Exact sRGB backdrop color shared with gl.clearColor so infinite floor melts invisibly into cyclorama
vec3 studioBackdropSrgb() {
  return mix(vec3(0.055, 0.065, 0.090), vec3(0.840, 0.866, 0.906), uLightTheme);
}

// Procedural Automotive Photography Studio (Overhead Dual Softbox Strips + Side Horizon Rim + Key Glow)
vec3 sampleStudioEnv(vec3 dir, float rough) {
  vec3 d = normalize(dir);
  float up = d.y;

  vec3 darkTop   = vec3(0.065, 0.080, 0.115);
  vec3 darkHoriz = vec3(0.245, 0.285, 0.365);
  vec3 darkFloor = vec3(0.045, 0.055, 0.075);

  vec3 lightTop   = vec3(0.50, 0.54, 0.62);
  vec3 lightHoriz = vec3(0.84, 0.88, 0.94);
  vec3 lightFloor = vec3(0.32, 0.36, 0.42);

  vec3 cTop   = mix(darkTop, lightTop, uLightTheme);
  vec3 cHoriz = mix(darkHoriz, lightHoriz, uLightTheme);
  vec3 cFloor = mix(darkFloor, lightFloor, uLightTheme);

  vec3 env = up >= 0.0
    ? mix(cHoriz, cTop, pow(up, 0.50))
    : mix(cHoriz * 0.50, cFloor, pow(-up, 0.45));

  float blur = 0.032 + rough * 0.34;
  // Twin overhead softbox light strips sweeping along hood, windshield, and fenders
  float strip1 = smoothstep(0.26 + blur, 0.05, abs(d.x - 0.34))
               * smoothstep(0.88 + blur, 0.44, abs(d.z))
               * smoothstep(0.30, 0.76, up);
  float strip2 = smoothstep(0.26 + blur, 0.05, abs(d.x + 0.34))
               * smoothstep(0.88 + blur, 0.44, abs(d.z))
               * smoothstep(0.30, 0.76, up);
  // Crisp side horizon strip sculpting body lines & haunches
  float sideBand = smoothstep(0.17 + blur, 0.012, abs(up - 0.13))
                 * (0.48 + 0.52 * smoothstep(-0.2, 0.9, abs(d.x)));
  float keyGlow = pow(max(0.0, dot(d, normalize(vec3(0.46, 0.56, 0.68)))), mix(26.0, 4.0, rough));

  env += vec3(2.75, 2.82, 3.00) * (strip1 + strip2) * mix(1.0, 0.35, rough);
  env += vec3(0.62, 0.70, 0.84) * sideBand * mix(0.72, 0.34, rough);
  env += vec3(1.20, 1.16, 1.10) * keyGlow * 0.58;
  return env;
}

float D_GGX(float ndh, float r) {
  float a = r * r;
  float a2 = a * a;
  float d = (ndh * ndh) * (a2 - 1.0) + 1.0;
  return a2 / max(PI * d * d, 1e-5);
}

float G_Schlick(float ndv, float ndl, float r) {
  float k = (r + 1.0);
  k = (k * k) / 8.0;
  return (ndv / (ndv * (1.0 - k) + k)) * (ndl / (ndl * (1.0 - k) + k));
}

vec3 F_Schlick(float cosT, vec3 F0) {
  return F0 + (1.0 - F0) * pow(clamp(1.0 - cosT, 0.0, 1.0), 5.0);
}

vec3 acesToneMap(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}

vec4 sampleWrapZone(vec2 baseUv, vec4 xf, vec3 fl) {
  if (fl.x < 0.5) return vec4(0.0);
  vec2 p = baseUv - 0.5 - xf.xy;
  if (fl.y > 0.5) p.x = -p.x;
  float c = cos(xf.w);
  float s = sin(xf.w);
  p = vec2(p.x * c - p.y * s, p.x * s + p.y * c);
  p /= max(0.30, xf.z);
  vec2 uv = p + 0.5;
  float feather = fl.z;
  if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
    return vec4(0.0);
  }
  float dEdge = min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y));
  float mask = (feather > 0.005) ? smoothstep(0.0, feather, dEdge) : smoothstep(0.0, 0.025, dEdge);
  vec4 tex = texture(uWrapTex, clamp(uv, 0.0, 1.0));
  return vec4(tex.rgb, tex.a * mask);
}

void main() {
  vec3 N = normalize(vWorldNrm);
  vec3 V = normalize(uCamPos - vWorldPos);
  if (dot(N, V) < 0.0) N = -N;
  float ndv = max(dot(N, V), 0.001);
  vec3 R = reflect(-V, N);
  int m = uMatId;

  // 1. Seamless Infinite Studio Floor (mat 8)
  if (m == 8) {
    vec2 p = vWorldPos.xz;
    float bodyShadow = length(vec2(p.x / 1.02, p.y / 2.38));
    float ao = smoothstep(0.60, 1.28, bodyShadow);
    float wAO = 1.0;
    float wx = mix(0.81, 0.84, uIsModelY);
    float wz = mix(1.44, 1.45, uIsModelY);
    for (int i = 0; i < 4; i++) {
      float sx = (i == 0 || i == 2) ? -wx : wx;
      float sz = (i < 2) ? wz : -wz;
      float wd = length(vec2((p.x - sx) / 0.24, (p.y - sz) / 0.36));
      wAO *= smoothstep(0.30, 1.20, wd);
    }
    float shadow = mix(0.04, 1.0, ao * mix(0.30, 1.0, wAO));
    float rad = length(p);

    vec3 darkFloor  = mix(vec3(0.050, 0.060, 0.085), vec3(0.014, 0.017, 0.025), smoothstep(1.2, 6.5, rad));
    vec3 lightFloor = mix(vec3(0.68, 0.72, 0.79), vec3(0.55, 0.60, 0.67), smoothstep(1.2, 6.5, rad));
    vec3 floorBase  = mix(darkFloor, lightFloor, uLightTheme);

    vec3 envRef = sampleStudioEnv(R, 0.22) * mix(0.22, 0.09, uLightTheme);
    float fres = pow(1.0 - ndv, 4.0);
    vec3 colLin = (floorBase + envRef * (0.28 + 0.54 * fres)) * shadow;

    // Subtle cool-white headlamp bounce & crimson rear lightbar reflection on studio floor
    float headGlow = exp(-length(vec2(p.x * 0.78, (p.y - 2.95) * 0.72)) * 1.45);
    float tailGlow = exp(-length(vec2(p.x * 0.78, (p.y + 2.88) * 0.80)) * 1.60);
    colLin += vec3(0.26, 0.30, 0.40) * headGlow * mix(0.42, 0.10, uLightTheme);
    colLin += vec3(0.56, 0.04, 0.08) * tailGlow * mix(0.55, 0.14, uLightTheme);

    vec3 colSrgb = pow(acesToneMap(colLin), vec3(1.0 / 2.2));
    float edgeFade = smoothstep(3.8, 10.6, rad);
    colSrgb = mix(colSrgb, studioBackdropSrgb(), edgeFade);
    fragColor = vec4(colSrgb, 1.0);
    return;
  }

  // 2. Material Parameters
  vec3 albedo = uPaintColor;
  float metallic = uPaintMetallic;
  float rough = uPaintRoughness;
  float clearcoat = uClearcoat;
  vec3 emissive = vec3(0.0);
  float alpha = 1.0;

  if (m == 0) {
    // Automotive Clearcoat Paint + 4-Zone Custom Itasha / Full-Tile Vinyl Wrap Projection
    if (uHasWrap > 0.5) {
      vec4 w = vec4(0.0);
      if (uWrapMode < 0.5) {
        // Full-body continuous tile/livery wrap (ideal for Martini stripes & Forged Carbon)
        float uTop = clamp(0.5 - vWorldPos.x / 1.62, 0.0, 1.0);
        float vHood = clamp((2.16 - vWorldPos.z) / 1.72, 0.0, 1.0);
        float vRear = clamp((vWorldPos.z + 2.32) / 1.50, 0.0, 1.0);
        vec2 uvTop = vec2(uTop, (vWorldPos.z >= -0.15) ? vHood : vRear);
        float sideSign = (N.x >= 0.0) ? 1.0 : -1.0;
        vec2 uvSide = vec2(clamp(0.5 + sideSign * (vWorldPos.z + 0.06) / 1.48, 0.0, 1.0), clamp((vWorldPos.y - 0.16) / 0.98, 0.0, 1.0));
        float sideWeight = smoothstep(0.42, 0.72, abs(N.x));
        w = mix(texture(uWrapTex, uvTop), texture(uWrapTex, uvSide), sideWeight);
      } else {
        // Independent Zoned Itasha Placement (Hood / Left Doors / Right Doors / Trunk)
        vec2 uvHood = vec2(0.5 - vWorldPos.x / 1.56, (2.14 - vWorldPos.z) / 1.68);
        vec2 uvLeft = vec2(0.5 + (vWorldPos.z + 0.06) / 1.56, (vWorldPos.y - 0.16) / 0.98);
        vec2 uvRight = vec2(0.5 - (vWorldPos.z + 0.06) / 1.56, (vWorldPos.y - 0.16) / 0.98);
        vec2 uvTrunk = vec2(0.5 + vWorldPos.x / 1.46, (vWorldPos.y - 0.36) / 0.92);

        float mHood  = smoothstep(0.26, 0.56, vWorldPos.z) * smoothstep(0.22, 0.52, N.y) * (1.0 - smoothstep(0.42, 0.70, abs(N.x)));
        float mLeft  = smoothstep(0.36, 0.68, N.x);
        float mRight = smoothstep(0.36, 0.68, -N.x);
        float mTrunk = smoothstep(-0.78, -1.16, vWorldPos.z) * (1.0 - smoothstep(0.42, 0.70, abs(N.x)));

        vec4 cHood  = sampleWrapZone(uvHood,  uHoodXform,  uHoodFlags);  cHood.a  *= mHood;
        vec4 cLeft  = sampleWrapZone(uvLeft,  uLeftXform,  uLeftFlags);  cLeft.a  *= mLeft;
        vec4 cRight = sampleWrapZone(uvRight, uRightXform, uRightFlags); cRight.a *= mRight;
        vec4 cTrunk = sampleWrapZone(uvTrunk, uTrunkXform, uTrunkFlags); cTrunk.a *= mTrunk;

        float totalA = clamp(cHood.a + cLeft.a + cRight.a + cTrunk.a, 0.0, 1.0);
        vec3 sumRgb = cHood.rgb * cHood.a + cLeft.rgb * cLeft.a + cRight.rgb * cRight.a + cTrunk.rgb * cTrunk.a;
        float denom = max(cHood.a + cLeft.a + cRight.a + cTrunk.a, 1e-4);
        w = vec4(sumRgb / denom, totalA);
      }
      vec3 wrapLin = pow(max(w.rgb, 0.0), vec3(2.2));
      albedo = mix(albedo, wrapLin, w.a);
      // Gloss vinyl laminate keeps anime artwork vivid & rich while retaining real clearcoat reflections
      metallic = mix(metallic, min(metallic, 0.14), w.a);
      rough = mix(rough, clamp(rough, 0.16, 0.34), w.a);
    }
    if (metallic > 0.25) {
      float flake = fract(sin(dot(floor(vWorldPos * 320.0), vec3(12.9898, 78.233, 37.719))) * 43758.5453);
      albedo *= 0.965 + 0.07 * flake;
    }
  } else if (m == 1) {
    // Smoked Panoramic & Side Automotive Glass (Fresnel-driven alpha shows interior cleanly!)
    albedo = vec3(0.012, 0.018, 0.026);
    metallic = 0.0;
    rough = 0.028;
    clearcoat = 1.0;
    alpha = mix(0.68, 0.96, pow(1.0 - ndv, 2.8));
  } else if (m == 12) {
    // Clear Optical Headlight / Taillight Outer Lens
    albedo = vec3(0.06, 0.07, 0.09);
    metallic = 0.0;
    rough = 0.025;
    clearcoat = 1.0;
    alpha = mix(0.14, 0.62, pow(1.0 - ndv, 2.8));
  } else if (m == 2) {
    // Satin Matte Black Trim & Diffuser
    albedo = vec3(0.026, 0.029, 0.034);
    metallic = 0.08;
    rough = 0.42;
    clearcoat = 0.12;
  } else if (m == 13) {
    // Gloss Piano Black Trim (Window Surround, Mirror Caps/Stalks, Camera Pods)
    albedo = vec3(0.014, 0.016, 0.021);
    metallic = 0.10;
    rough = 0.11;
    clearcoat = 0.88;
  } else if (m == 3) {
    // Cool-White LED Headlights & Juniper Full-Width DRL Lightbar
    albedo = vec3(0.95, 0.98, 1.0);
    metallic = 0.0;
    rough = 0.12;
    clearcoat = 0.8;
    emissive = vec3(2.85, 3.10, 3.60);
  } else if (m == 4) {
    // Ruby-Crimson LED Taillights & Juniper Indirect Rear Lightbar
    albedo = vec3(0.65, 0.02, 0.04);
    metallic = 0.0;
    rough = 0.14;
    clearcoat = 0.85;
    emissive = vec3(3.15, 0.09, 0.15);
  } else if (m == 14) {
    // Amber Side Marker Reflector
    albedo = vec3(0.85, 0.32, 0.03);
    metallic = 0.1;
    rough = 0.18;
    clearcoat = 0.8;
    emissive = vec3(1.10, 0.34, 0.02);
  } else if (m == 5) {
    // Satin Dark Rubber Tire
    albedo = vec3(0.024, 0.026, 0.030);
    metallic = 0.0;
    rough = 0.78;
    clearcoat = 0.0;
  } else if (m == 6) {
    // Switchable Real Alloy Wheel Finish (0=Gunmetal, 1=Stealth Black, 2=Titanium, 3=Forged Silver)
    if (uWheelStyle < 0.5) {
      albedo = vec3(0.18, 0.20, 0.24); metallic = 0.62; rough = 0.28; clearcoat = 0.35;
    } else if (uWheelStyle < 1.5) {
      albedo = vec3(0.030, 0.033, 0.040); metallic = 0.40; rough = 0.16; clearcoat = 0.85;
    } else if (uWheelStyle < 2.5) {
      albedo = vec3(0.46, 0.50, 0.56); metallic = 0.68; rough = 0.24; clearcoat = 0.45;
    } else {
      albedo = vec3(0.84, 0.87, 0.91); metallic = 0.62; rough = 0.22; clearcoat = 0.50;
    }
  } else if (m == 7) {
    // Performance Crimson Brake Calipers
    albedo = vec3(0.82, 0.035, 0.06);
    metallic = 0.22;
    rough = 0.20;
    clearcoat = 0.90;
  } else if (m == 9) {
    // Mirror Chrome / Brushed Steel Brake Rotors & Emblems
    albedo = vec3(0.74, 0.77, 0.82);
    metallic = 0.95;
    rough = 0.16;
    clearcoat = 0.25;
  } else if (m == 11) {
    // Cabin Interior (Seats, Steering Wheel, Dashboard)
    albedo = vec3(0.055, 0.058, 0.065);
    metallic = 0.02;
    rough = 0.68;
    clearcoat = 0.0;
  }

  // 3. Three-Point Automotive Studio Lighting (Key + Back Rim + Side Fill) + Clearcoat GGX + IBL
  vec3 F0 = mix(vec3(0.04), albedo, metallic);
  vec3 Lo = vec3(0.0);

  vec3 lDirs[3];
  lDirs[0] = normalize(vec3(0.55, 0.82, 0.55));
  lDirs[1] = normalize(vec3(-0.62, 0.58, -0.52));
  lDirs[2] = normalize(vec3(-0.78, 0.34, 0.48));
  vec3 lCols[3];
  lCols[0] = vec3(2.35, 2.40, 2.52);
  lCols[1] = vec3(1.45, 1.52, 1.68);
  lCols[2] = vec3(1.15, 1.22, 1.35);

  for (int i = 0; i < 3; i++) {
    vec3 L = lDirs[i];
    vec3 H = normalize(V + L);
    float ndl = max(dot(N, L), 0.0);
    if (ndl <= 0.0) continue;
    float ndh = max(dot(N, H), 0.0);
    float vdh = max(dot(V, H), 0.0);

    vec3 F = F_Schlick(vdh, F0);
    float D = D_GGX(ndh, rough);
    float G = G_Schlick(ndv, ndl, rough);
    vec3 spec = (D * G * F) / max(4.0 * ndv * ndl, 1e-4);
    vec3 kd = (1.0 - F) * (1.0 - metallic);
    Lo += (kd * albedo / PI + spec) * lCols[i] * ndl;

    if (clearcoat > 0.01) {
      float Fc = 0.04 + 0.96 * pow(clamp(1.0 - vdh, 0.0, 1.0), 5.0);
      float Dc = D_GGX(ndh, 0.050);
      float Gc = G_Schlick(ndv, ndl, 0.050);
      Lo += vec3(Dc * Gc * Fc / max(4.0 * ndv * ndl, 1e-4)) * clearcoat * lCols[i] * ndl;
    }
  }

  vec3 envDiff = sampleStudioEnv(N, 0.92);
  vec3 envSpec = sampleStudioEnv(R, rough);
  vec3 Fenv = F_Schlick(ndv, F0);
  float groundAO = smoothstep(0.03, 0.48, vWorldPos.y);
  vec3 ambient = ((1.0 - Fenv) * (1.0 - metallic) * albedo * envDiff * 0.82
                + Fenv * envSpec * mix(0.92, 0.42, rough)) * mix(0.50, 1.0, groundAO);

  if (clearcoat > 0.01) {
    float Fcc = 0.04 + 0.96 * pow(1.0 - ndv, 5.0);
    float ccBoost = (m == 1 || m == 12) ? 1.45 : 1.00;
    ambient += sampleStudioEnv(R, 0.030) * Fcc * clearcoat * ccBoost;
  }

  vec3 color = ambient + Lo + emissive;
  color = pow(acesToneMap(color), vec3(1.0 / 2.2));
  fragColor = vec4(color, alpha);
}
`;

function compileShader(gl, type, src) {
  const s = gl.createShader(type);
  gl.shaderSource(s, src);
  gl.compileShader(s);
  if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) {
    const err = gl.getShaderInfoLog(s);
    gl.deleteShader(s);
    throw new Error(err || 'shader compile failed');
  }
  return s;
}

// ------------------------------------------------ Public Stage Controller

class Car3DStage {
  constructor(canvas, opts = {}) {
    this.canvas = canvas;
    this.gl = canvas.getContext('webgl2', { antialias: true, alpha: false, powerPreference: 'high-performance' });
    if (!this.gl) {
      this.supported = false;
      return;
    }
    this.supported = true;
    const gl = this.gl;

    const vs = compileShader(gl, gl.VERTEX_SHADER, VS_SRC);
    const fs = compileShader(gl, gl.FRAGMENT_SHADER, FS_SRC);
    this.prog = gl.createProgram();
    gl.attachShader(this.prog, vs);
    gl.attachShader(this.prog, fs);
    gl.linkProgram(this.prog);
    if (!gl.getProgramParameter(this.prog, gl.LINK_STATUS)) {
      throw new Error(gl.getProgramInfoLog(this.prog) || 'program link failed');
    }
    gl.deleteShader(vs);
    gl.deleteShader(fs);

    this.u = {
      viewProj: gl.getUniformLocation(this.prog, 'uViewProj'),
      camPos: gl.getUniformLocation(this.prog, 'uCamPos'),
      paintColor: gl.getUniformLocation(this.prog, 'uPaintColor'),
      paintMetallic: gl.getUniformLocation(this.prog, 'uPaintMetallic'),
      paintRoughness: gl.getUniformLocation(this.prog, 'uPaintRoughness'),
      clearcoat: gl.getUniformLocation(this.prog, 'uClearcoat'),
      lightTheme: gl.getUniformLocation(this.prog, 'uLightTheme'),
      isModelY: gl.getUniformLocation(this.prog, 'uIsModelY'),
      wheelStyle: gl.getUniformLocation(this.prog, 'uWheelStyle'),
      hasWrap: gl.getUniformLocation(this.prog, 'uHasWrap'),
      wrapMode: gl.getUniformLocation(this.prog, 'uWrapMode'),
      hoodXform: gl.getUniformLocation(this.prog, 'uHoodXform'),
      hoodFlags: gl.getUniformLocation(this.prog, 'uHoodFlags'),
      leftXform: gl.getUniformLocation(this.prog, 'uLeftXform'),
      leftFlags: gl.getUniformLocation(this.prog, 'uLeftFlags'),
      rightXform: gl.getUniformLocation(this.prog, 'uRightXform'),
      rightFlags: gl.getUniformLocation(this.prog, 'uRightFlags'),
      trunkXform: gl.getUniformLocation(this.prog, 'uTrunkXform'),
      trunkFlags: gl.getUniformLocation(this.prog, 'uTrunkFlags'),
      matId: gl.getUniformLocation(this.prog, 'uMatId'),
      wrapTex: gl.getUniformLocation(this.prog, 'uWrapTex'),
    };

    this.wrapTex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this.wrapTex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([0, 0, 0, 0]));
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);

    this.state = {
      body: opts.body || 'model_y',
      wheel: opts.wheel || 'uberturbine',
      paintHex: opts.paintHex || '#d8dde6',
      finish: opts.finish || 'metallic',
      lightTheme: !!opts.lightTheme,
      wrapUrl: opts.wrapUrl || '',
      hasWrap: false,
      autoSpin: opts.autoSpin !== false,
      wrapLayout: opts.wrapLayout || defaultWrapLayout(),
    };

    this.yaw = 0.64;
    this.pitch = 0.19;
    this.dist = 6.25;
    this.targetYaw = this.yaw;
    this.targetPitch = this.pitch;
    this.targetDist = this.dist;
    this.dragging = false;
    this.lastX = 0;
    this.lastY = 0;
    this.lastTs = 0;
    this.destroyed = false;
    this.paused = false;
    this.inView = true;
    this.needsRender = true;
    this.raf = 0;
    this.cssWidth = 0;
    this.cssHeight = 0;
    this.loadSeq = 0;

    this.floorMesh = buildFloorMesh(gl);
    this.carOpaque = [];
    this.carGlass = [];

    this.bindObservers();
    this.loadBodyModel(this.state.body);
    if (this.state.wrapUrl) this.setWrapUrl(this.state.wrapUrl);
    this.bindInput();
    this.requestFrame();
  }

  bindObservers() {
    this.cssWidth = this.canvas.clientWidth || 0;
    this.cssHeight = this.canvas.clientHeight || 0;
    if (typeof ResizeObserver !== 'undefined') {
      this._ro = new ResizeObserver((entries) => {
        for (const entry of entries) {
          const cr = entry.contentRect;
          this.cssWidth = cr.width;
          this.cssHeight = cr.height;
        }
        this.requestFrame();
      });
      this._ro.observe(this.canvas);
    }
    if (typeof IntersectionObserver !== 'undefined') {
      this._io = new IntersectionObserver((entries) => {
        const entry = entries[entries.length - 1];
        const next = !!entry && entry.isIntersecting && entry.intersectionRatio > 0;
        if (next !== this.inView) {
          this.inView = next;
          if (next) this.requestFrame();
          else this.stopLoop();
        }
      }, { threshold: 0.01 });
      this._io.observe(this.canvas);
    }
    this._onVis = () => {
      if (document.hidden) this.stopLoop();
      else this.requestFrame();
    };
    document.addEventListener('visibilitychange', this._onVis);
  }

  stopLoop() {
    if (this.raf) {
      cancelAnimationFrame(this.raf);
      this.raf = 0;
    }
    this.lastTs = 0;
  }

  requestFrame() {
    if (this.destroyed) return;
    this.needsRender = true;
    if (this.paused || !this.inView || document.hidden) return;
    if (!this.raf) {
      this.lastTs = 0;
      this.raf = requestAnimationFrame((ts) => this.tick(ts));
    }
  }

  pause() {
    this.paused = true;
    this.stopLoop();
  }

  resume() {
    this.paused = false;
    this.cssWidth = this.canvas.clientWidth || this.cssWidth;
    this.cssHeight = this.canvas.clientHeight || this.cssHeight;
    this.requestFrame();
  }

  async loadBodyModel(bodyKey) {
    const spec = BODY_SPECS[bodyKey] || BODY_SPECS.model_y;
    const seq = ++this.loadSeq;
    try {
      const parsed = await fetchGlbParsed(spec.url);
      if (this.destroyed || seq !== this.loadSeq) return;
      const gl = this.gl;
      disposeDrawList(gl, this.carOpaque);
      disposeDrawList(gl, this.carGlass);
      this.carOpaque = parsed.opaque.map((p) => uploadPrimitiveToGl(gl, p));
      this.carGlass = parsed.transparent.map((p) => uploadPrimitiveToGl(gl, p));
      this.requestFrame();
    } catch (e) {
      console.error('EvuiCar3D failed loading model:', spec.url, e);
    }
  }

  update(patch) {
    if (!this.supported || this.destroyed) return;
    if (patch.body && patch.body !== this.state.body) {
      this.state.body = patch.body;
      this.loadBodyModel(this.state.body);
    }
    if (patch.wheel) this.state.wheel = patch.wheel;
    if (patch.paintHex) this.state.paintHex = patch.paintHex;
    if (patch.finish) this.state.finish = patch.finish;
    if (typeof patch.lightTheme === 'boolean') this.state.lightTheme = patch.lightTheme;
    if (typeof patch.autoSpin === 'boolean') this.state.autoSpin = patch.autoSpin;
    if (patch.wrapLayout) this.state.wrapLayout = patch.wrapLayout;
    if ('wrapUrl' in patch && patch.wrapUrl !== this.state.wrapUrl) {
      this.setWrapUrl(patch.wrapUrl || '');
    }
    this.requestFrame();
  }

  setViewPreset(name) {
    this.state.autoSpin = false;
    let desiredYaw = 0.64, desiredPitch = 0.19, desiredDist = 6.25;
    if (name === 'side') { desiredYaw = Math.PI * 0.5; desiredPitch = 0.11; desiredDist = 6.95; }
    else if (name === 'rear34') { desiredYaw = Math.PI - 0.62; desiredPitch = 0.20; desiredDist = 6.25; }
    else if (name === 'top') { desiredYaw = 0.0; desiredPitch = 1.15; desiredDist = 6.75; }
    const twoPi = Math.PI * 2;
    const delta = ((desiredYaw - this.yaw) % twoPi + twoPi + Math.PI) % twoPi - Math.PI;
    this.targetYaw = this.yaw + delta;
    this.targetPitch = desiredPitch;
    this.targetDist = desiredDist;
    this.requestFrame();
  }

  setWrapUrl(url) {
    this.state.wrapUrl = url;
    if (!url) {
      this.state.hasWrap = false;
      this.requestFrame();
      return;
    }
    const img = new Image();
    img.crossOrigin = 'anonymous';
    img.onload = () => {
      if (this.destroyed || this.state.wrapUrl !== url) return;
      const gl = this.gl;
      gl.bindTexture(gl.TEXTURE_2D, this.wrapTex);
      gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, img);
      gl.generateMipmap(gl.TEXTURE_2D);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
      this.state.hasWrap = true;
      this.requestFrame();
    };
    img.onerror = () => {
      if (this.state.wrapUrl === url) {
        this.state.hasWrap = false;
        this.requestFrame();
      }
    };
    img.src = url;
  }

  bindInput() {
    const c = this.canvas;
    const onDown = (e) => {
      this.dragging = true;
      this.state.autoSpin = false;
      this.lastX = e.clientX;
      this.lastY = e.clientY;
      try { c.setPointerCapture(e.pointerId); } catch {}
      this.requestFrame();
    };
    const onMove = (e) => {
      if (!this.dragging) return;
      const dx = e.clientX - this.lastX;
      const dy = e.clientY - this.lastY;
      this.lastX = e.clientX;
      this.lastY = e.clientY;
      this.targetYaw -= dx * 0.0095;
      this.targetPitch = clamp(this.targetPitch + dy * 0.0065, 0.08, 1.24);
      this.requestFrame();
    };
    const onUp = () => { this.dragging = false; this.requestFrame(); };
    const onWheel = (e) => {
      e.preventDefault();
      this.targetDist = clamp(this.targetDist + Math.sign(e.deltaY) * 0.35, 4.2, 8.8);
      this.requestFrame();
    };
    c.addEventListener('pointerdown', onDown);
    c.addEventListener('pointermove', onMove);
    c.addEventListener('pointerup', onUp);
    c.addEventListener('pointercancel', onUp);
    c.addEventListener('wheel', onWheel, { passive: false });
    this._cleanup = () => {
      c.removeEventListener('pointerdown', onDown);
      c.removeEventListener('pointermove', onMove);
      c.removeEventListener('pointerup', onUp);
      c.removeEventListener('pointercancel', onUp);
      c.removeEventListener('wheel', onWheel);
    };
  }

  resizeIfNeeded() {
    // Cap DPR at 1.5x (cuts Retina fragment load by 44% while staying 1:1 on Tesla 1920x1200)
    // and rely on ResizeObserver instead of per-frame clientWidth/clientHeight layout reflow.
    const dpr = Math.min(window.devicePixelRatio || 1, 1.5);
    const cw = this.cssWidth || this.canvas.clientWidth;
    const ch = this.cssHeight || this.canvas.clientHeight;
    if (cw <= 0 || ch <= 0) return false;
    const w = Math.max(1, Math.round(cw * dpr));
    const h = Math.max(1, Math.round(ch * dpr));
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
    }
    return true;
  }

  drawPrim(item) {
    const gl = this.gl;
    gl.uniform1i(this.u.matId, item.matId);
    gl.bindVertexArray(item.vao);
    if (item.ebo) gl.drawElements(gl.TRIANGLES, item.count, item.type, 0);
    else gl.drawArrays(gl.TRIANGLES, 0, item.count);
  }

  tick(ts) {
    this.raf = 0;
    if (this.destroyed || this.paused || !this.inView || document.hidden) {
      this.lastTs = 0;
      return;
    }
    const dt = Math.min(0.05, this.lastTs ? (ts - this.lastTs) / 1000 : 0.016);
    this.lastTs = ts;

    if (this.state.autoSpin && !this.dragging) {
      this.targetYaw += dt * 0.24;
    }
    const k = 1 - Math.exp(-dt * 9.5);
    this.yaw = lerp(this.yaw, this.targetYaw, k);
    this.pitch = lerp(this.pitch, this.targetPitch, k);
    this.dist = lerp(this.dist, this.targetDist, k);

    const settling =
      Math.abs(this.targetYaw - this.yaw) > 5e-4 ||
      Math.abs(this.targetPitch - this.pitch) > 5e-4 ||
      Math.abs(this.targetDist - this.dist) > 5e-4;
    if (!settling && !this.state.autoSpin && !this.dragging) {
      this.yaw = this.targetYaw;
      this.pitch = this.targetPitch;
      this.dist = this.targetDist;
    }

    if (!this.resizeIfNeeded()) return;
    this.needsRender = false;
    const gl = this.gl;
    gl.viewport(0, 0, this.canvas.width, this.canvas.height);
    gl.enable(gl.DEPTH_TEST);
    gl.depthFunc(gl.LEQUAL);
    gl.depthMask(true);
    gl.disable(gl.BLEND);
    const bg = this.state.lightTheme ? [0.840, 0.866, 0.906] : [0.055, 0.065, 0.090];
    gl.clearColor(bg[0], bg[1], bg[2], 1.0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);

    const aspect = this.canvas.width / Math.max(1, this.canvas.height);
    const effDist = this.dist * Math.max(0.94, 1.40 / Math.max(0.72, aspect));
    const target = [0, 0.62, 0];
    const cp = Math.cos(this.pitch), sp = Math.sin(this.pitch);
    const cam = [
      Math.sin(this.yaw) * cp * effDist,
      target[1] + sp * effDist,
      Math.cos(this.yaw) * cp * effDist,
    ];
    const vp = mat4Mul(mat4Perspective(0.55, aspect, 0.15, 45.0), mat4LookAt(cam, target, [0, 1, 0]));

    const rgb = hexToLinearRgb(this.state.paintHex);
    const fin = this.state.finish;
    // Physically accurate automotive basecoat+flake metallic (0.38 keeps Pearl White & Ultra Red luminous instead of dark chrome!)
    const metallic = fin === 'gloss' ? 0.04 : fin === 'matte' ? 0.12 : 0.38;
    const roughness = fin === 'gloss' ? 0.085 : fin === 'matte' ? 0.54 : 0.22;
    const clearcoat = fin === 'matte' ? 0.08 : 1.0;

    gl.useProgram(this.prog);
    gl.uniformMatrix4fv(this.u.viewProj, false, vp);
    gl.uniform3fv(this.u.camPos, cam);
    gl.uniform3fv(this.u.paintColor, rgb);
    gl.uniform1f(this.u.paintMetallic, metallic);
    gl.uniform1f(this.u.paintRoughness, roughness);
    gl.uniform1f(this.u.clearcoat, clearcoat);
    gl.uniform1f(this.u.lightTheme, this.state.lightTheme ? 1.0 : 0.0);
    gl.uniform1f(this.u.isModelY, this.state.body === 'model_y' ? 1.0 : 0.0);
    gl.uniform1f(this.u.wheelStyle, WHEEL_STYLE_ID[this.state.wheel] ?? 0);
    gl.uniform1f(this.u.hasWrap, this.state.hasWrap ? 1.0 : 0.0);
    const wl = this.state.wrapLayout || defaultWrapLayout();
    const isZoned = wl.mode !== 'full_tile';
    gl.uniform1f(this.u.wrapMode, isZoned ? 1.0 : 0.0);
    const feather = Number.isFinite(wl.feather) ? wl.feather : 0.20;
    const setZone = (xLoc, fLoc, z) => {
      const zz = z || {};
      gl.uniform4f(xLoc, Number(zz.ox || 0), Number(zz.oy || 0), Number(zz.scale || 1), ((Number(zz.rot || 0)) * Math.PI) / 180);
      gl.uniform3f(fLoc, zz.enabled ? 1.0 : 0.0, zz.mirror ? 1.0 : 0.0, feather);
    };
    setZone(this.u.hoodXform, this.u.hoodFlags, wl.hood);
    setZone(this.u.leftXform, this.u.leftFlags, wl.left);
    setZone(this.u.rightXform, this.u.rightFlags, wl.right);
    setZone(this.u.trunkXform, this.u.trunkFlags, wl.trunk);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.wrapTex);
    gl.uniform1i(this.u.wrapTex, 0);

    // Pass 1a: Infinite Studio Floor (single plane, culling off)
    gl.disable(gl.CULL_FACE);
    this.drawPrim(this.floorMesh);

    // Pass 1b: Opaque Car Geometry with backface culling (halves GPU shading work across ~100k tris)
    gl.enable(gl.CULL_FACE);
    gl.cullFace(gl.BACK);
    for (const item of this.carOpaque) this.drawPrim(item);

    // Pass 2: Fresnel Alpha-Blended Tinted Panoramic Glass & Optical Headlight Lenses
    if (this.carGlass.length) {
      gl.disable(gl.CULL_FACE);
      gl.enable(gl.BLEND);
      gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
      gl.depthMask(false);
      for (const item of this.carGlass) this.drawPrim(item);
      gl.depthMask(true);
      gl.disable(gl.BLEND);
    }
    gl.bindVertexArray(null);

    if (this.state.autoSpin || this.dragging || settling || this.needsRender) {
      this.raf = requestAnimationFrame((t) => this.tick(t));
    } else {
      this.lastTs = 0;
    }
  }

  destroy() {
    this.destroyed = true;
    this.stopLoop();
    this._ro?.disconnect();
    this._io?.disconnect();
    if (this._onVis) document.removeEventListener('visibilitychange', this._onVis);
    this._cleanup?.();
    if (this.gl) {
      disposeDrawList(this.gl, [this.floorMesh]);
      disposeDrawList(this.gl, this.carOpaque);
      disposeDrawList(this.gl, this.carGlass);
      this.gl.deleteTexture(this.wrapTex);
      this.gl.deleteProgram(this.prog);
    }
  }
}

function defaultWrapLayout() {
  return {
    mode: 'full_itasha',
    feather: 0.20,
    hood:  { enabled: true,  ox: 0, oy: 0, scale: 1.0, rot: 0, mirror: false },
    left:  { enabled: true,  ox: 0, oy: 0, scale: 1.0, rot: 0, mirror: false },
    right: { enabled: true,  ox: 0, oy: 0, scale: 1.0, rot: 0, mirror: false },
    trunk: { enabled: false, ox: 0, oy: 0, scale: 1.0, rot: 0, mirror: false },
  };
}

window.EvuiCar3D = {
  create: (canvas, opts) => new Car3DStage(canvas, opts),
  BODY_SPECS,
  defaultWrapLayout,
};
})();
