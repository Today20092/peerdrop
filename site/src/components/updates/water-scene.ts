/**
 * The water of /whats-new, drawn on the graphics card over the flat picture
 * in water.astro, which stays for browsers without WebGL 2. The page owns the
 * layout: ripples and drops are placed where the page put their elements, and
 * the colours are the site's tokens.
 *
 * All positions are CSS pixels. The camera looks level over the water, so a
 * point d pixels below the horizon is at depth focal / d.
 */

const maxRipples = 12
const maxDrops = 13

const vertex = `#version 300 es
void main() {
  vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
  gl_Position = vec4(p * 2.0 - 1.0, 0, 1);
}`

const head = `#version 300 es
precision highp float;
out vec4 outColor;
uniform vec2 size;     // CSS pixels
uniform float scale;   // canvas pixels for one CSS pixel
uniform float horizon; // from the top
uniform float time;
`

const sceneShader = `${head}
uniform float focal;
uniform float light;            // x of the glow behind the horizon
uniform vec4 ripples[${maxRipples}]; // x, depth, rings, brightness
uniform vec2 waves[${maxRipples}];   // when it starts, the length of one wave
uniform int rippleCount;
uniform vec4 drops[${maxDrops}];     // x, y, radius, kind: 0 landed, 1 next, 2 later
uniform int dropCount;
uniform vec3 night, blue, sky;

float hash(vec2 p) {
  p = fract(p * vec2(123.34, 456.21));
  p += dot(p, p + 45.32);
  return fract(p.x * p.y);
}
float noise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  f = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
  return mix(mix(hash(i), hash(i + vec2(1, 0)), f.x),
             mix(hash(i + vec2(0, 1)), hash(i + vec2(1, 1)), f.x), f.y);
}
float clouds(vec2 p) {
  float sum = 0.0, a = 0.5;
  for (int i = 0; i < 4; i++) {
    sum += a * noise(p);
    p = mat2(1.6, 1.2, -1.2, 1.6) * p + 7.3;
    a *= 0.5;
  }
  return sum;
}

// The air: night above, a soft light behind the horizon, thin mist across it.
vec3 air(vec2 p) {
  float up = max(p.y, 0.0);
  float x = (p.x - light) / size.x;
  vec3 c = mix(night * 0.55, night * 1.3 + blue * 0.035, exp(-up / 170.0));
  vec3 pale = mix(blue, sky, 0.45);
  c += pale * 0.085 * exp(-up / 85.0) * exp(-x * x * 5.0);
  c += pale * 0.2 * exp(-up / 20.0) * exp(-x * x * 9.0);
  c += sky * 0.42 * exp(-up / 9.0) * exp(-x * x * 34.0);
  float mist = clouds(vec2(p.x / 330.0 + time * 0.012, up / 75.0 - time * 0.006));
  c *= 0.45 + 1.1 * mist;
  c += blue * 0.05 * smoothstep(0.45, 0.85, mist) * exp(-up / 130.0);
  return c;
}

// A drop of glass: a ball that runs into a cone, seen from the side.
vec4 glass(vec2 p, vec4 drop, float soft) {
  vec2 q = (p - drop.xy) / drop.z;
  q.y = -q.y;
  if (abs(q.x) > 1.6 || q.y < -1.6 || q.y > 2.0) return vec4(0);
  float cone = smoothstep(0.55, 0.85, q.y);
  float ball = sqrt(max(1.0 - q.y * q.y, 0.0));
  float side = mix(ball, max(1.414 - q.y, 0.0), cone);
  float edge = q.y < 0.707 ? length(q) - 1.0 : (abs(q.x) + q.y - 1.414) * 0.707;
  float cover = smoothstep(soft, -soft, edge * drop.z);
  if (cover <= 0.0) return vec4(0);
  float z = sqrt(max(side * side - q.x * q.x, 0.0));
  vec3 n = normalize(vec3(q.x, mix(q.y, side, cone), z + 0.04));

  float rim = pow(1.0 - n.z, 2.6);
  vec3 toLight = normalize(vec3(-0.5, 0.75, 0.55));
  float shine = pow(max(dot(n, normalize(toLight + vec3(0, 0, 1))), 0.0), 90.0);
  float window = smoothstep(0.86, 0.97, dot(n, normalize(vec3(-0.55, 0.45, 0.72))));
  // Light that went through gathers on the far side.
  float through = pow(max(dot(n, normalize(vec3(0.35, -0.75, 0.45))), 0.0), 3.0);
  // The world upside down inside the drop.
  vec3 inside = air(vec2(light - n.x * size.x * 0.3, 34.0 + n.y * 90.0));

  vec3 c;
  float a;
  if (drop.w < 0.5) {
    c = blue * (0.1 + 0.95 * through) * (0.75 - 0.35 * n.y) + inside * 0.6 + sky * through * through * 0.55;
    c += mix(blue, sky, 0.55) * rim * 0.55 + sky * window * 0.1 + shine * 2.0;
    a = 1.0;
  } else {
    c = inside * 0.7 + blue * through * 0.3 + sky * through * through * 0.3;
    c += sky * rim * 0.42 + sky * window * 0.06 + shine * 1.3;
    a = 0.82;
  }
  if (drop.w > 1.5) {
    c = mix(blue, sky, 0.4) * 0.05 + c * 0.5;
    a = 0.5;
  }
  return vec4(c, a * cover);
}

vec3 halo(vec2 p, vec4 drop) {
  float d = length((p - drop.xy) / drop.z);
  if (drop.w < 0.5) return mix(blue, sky, 0.15) * (0.17 * exp(-d * 0.9) + 0.035 * exp(-d * 0.25));
  return blue * (drop.w < 1.5 ? 0.05 : 0.02) * exp(-d * 0.8);
}

void main() {
  vec2 p = vec2(gl_FragCoord.x, 0) / scale;
  p.y = size.y - gl_FragCoord.y / scale;
  float d = p.y - horizon;
  vec3 c;

  if (d <= 0.0) {
    c = air(vec2(p.x, -d));
  } else {
    d = max(d, 0.35);
    vec2 at = vec2(p.x - size.x * 0.5, focal) / d;
    float grain = focal / (d * d); // depth covered by one pixel
    vec2 slope = vec2(0);
    vec3 glow = vec3(0);

    for (int i = 0; i < rippleCount; i++) {
      float age = time - waves[i].x;
      float wave = waves[i].y;
      if (age <= 0.0) continue;
      vec2 to = at - ripples[i].xy;
      float r = length(to) + 1e-4;
      float w = r / wave;
      float rings = ripples[i].z;
      if (w > rings + 1.6) continue;
      // The rings run outwards and die at the edge of the day.
      float front = min(age * 3.4, rings + 0.35);
      float inPlace = smoothstep(front + 0.35, front - 0.45, w)
        * smoothstep(0.12, 0.7, w) * mix(1.0, 0.5, w / (rings + 0.4));
      float phase = 6.2832 * (w - time * 0.14);
      float thin = smoothstep(0.6, 0.2, grain / wave);
      float power = inPlace * thin * ripples[i].w;
      // The side of a wave that looks at the light is the bright one.
      vec2 toLamp = normalize(vec2((light - size.x * 0.5) / focal, 1.0) * 6.0 - at);
      float side = 0.62 - 0.75 * dot(to / r, toLamp) * cos(phase);
      slope += to / r * cos(phase) * power * 0.3;
      float crest = 0.5 + 0.5 * sin(phase);
      vec3 pale = mix(blue, sky, 0.3);
      glow += (sky * pow(crest, 12.0) * 0.1 + pale * (crest * crest * crest * 0.085 + 0.008)) * power * max(side, 0.08) * 1.35;
      // Far away the rings merge into one soft light.
      glow += pale * 0.05 * inPlace * (1.0 - thin) * ripples[i].w;
      glow += pale * 0.05 * exp(-w * w * 0.9) * min(age, 1.0) * ripples[i].w;
    }

    // A breath of wind.
    float calm = smoothstep(0.5, 0.02, grain * 1.2);
    vec2 a = at * 5.0 + vec2(time * 0.16, -time * 0.1);
    vec2 b = mat2(0.8, 0.6, -0.6, 0.8) * at * 13.0 - time * 0.24;
    float e = 0.12;
    slope += calm * 0.075 * vec2(noise(a + vec2(e, 0)) - noise(a - vec2(e, 0)),
                                 noise(a + vec2(0, e)) - noise(a - vec2(0, e))) / (2.0 * e);
    slope += calm * 0.022 * vec2(noise(b + vec2(e, 0)) - noise(b - vec2(e, 0)),
                                 noise(b + vec2(0, e)) - noise(b - vec2(0, e))) / (2.0 * e);

    vec3 view = normalize(vec3((p.x - size.x * 0.5) / focal, -d / focal, 1.0));
    vec3 n = normalize(vec3(-slope.x, 1.0, -slope.y));
    vec3 back = reflect(view, n);
    back.y = abs(back.y);
    float facing = clamp(dot(-view, n), 0.0, 1.0);
    float mirror = 0.05 + 0.95 * pow(1.0 - facing, 4.0);
    vec2 seen = vec2(size.x * 0.5 + focal * back.x / max(back.z, 0.12),
                     focal * back.y / max(back.z, 0.12));

    vec3 deep = night * 0.34 + blue * 0.018;
    c = mix(deep, air(seen) * 1.15, mirror);
    // The long glitter under the light.
    vec3 lamp = normalize(vec3((light - size.x * 0.5) / focal, 0.13, 1.0));
    float hit = max(dot(back, lamp), 0.0);
    c += sky * (pow(hit, 500.0) * 0.55 + pow(hit, 60.0) * 0.022);
    c += glow;

    // Drops stand on the water as long, broken shapes.
    vec2 bend = slope * vec2(-40.0, 45.0);
    for (int i = 0; i < dropCount; i++) {
      float foot = drops[i].w < 0.5 ? horizon + focal / ripples[rippleCount - 1].y : horizon;
      vec2 m = vec2(p.x + bend.x, 2.0 * foot - p.y + bend.y);
      vec4 g = glass(m, drops[i], drops[i].z * 0.3);
      float near = drops[i].w < 0.5 ? 0.34 : 0.16;
      c = mix(c, g.rgb, g.a * near);
      c += halo(m, drops[i]) * near;
    }
    // Mist lies on the far water.
    vec3 haze = air(vec2(p.x, 3.0));
    c = mix(c, haze, exp(-d / 11.0) * 0.85);
  }

  for (int i = 0; i < dropCount; i++) {
    c += halo(p, drops[i]);
    vec4 g = glass(p, drops[i], drops[i].w > 1.5 ? 2.2 : 0.8);
    c = mix(c, g.rgb, g.a);
  }
  outColor = vec4(sqrt(max(c, 0.0) * 0.5), 1);
}`

// Two passes of a wide, soft blur. The first one also shrinks the picture.
const blurShader = `${head}
uniform sampler2D source;
uniform vec2 direction;
void main() {
  vec2 uv = gl_FragCoord.xy / vec2(textureSize(source, 0)) * direction.x;
  vec2 dir = vec2(direction.y, 1.0 - direction.y);
  vec2 px = dir / vec2(textureSize(source, 0)) * direction.x;
  vec3 sum = vec3(0);
  float total = 0.0;
  for (int i = -8; i <= 8; i++) {
    float w = exp(-float(i * i) / 22.0);
    vec3 s = texture(source, uv + px * float(i)).rgb;
    sum += s * s * w;
    total += w;
  }
  outColor = vec4(sqrt(sum / total), 1);
}`

const lensShader = `${head}
uniform sampler2D source, soft, softer;
uniform float focus; // y of the newest drop
float hash(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }
void main() {
  vec2 uv = gl_FragCoord.xy / (size * scale);
  float y = size.y * (1.0 - uv.y);
  vec3 sharp = texture(source, uv).rgb, a = texture(soft, uv).rgb, b = texture(softer, uv).rgb;
  sharp *= sharp * 2.0; a *= a * 2.0; b *= b * 2.0;
  // The lens is sharp at the newest day and soft far behind and in front.
  float far = smoothstep(focus - 60.0, horizon, y) * smoothstep(horizon - 60.0, horizon, y);
  float close = smoothstep(focus + 110.0, size.y + 40.0, y);
  vec3 c = mix(sharp, a, clamp(far * 0.72 + close * 0.95, 0.0, 1.0));
  // Bright parts bleed.
  c += max(a - 0.04, 0.0) * 0.45 + max(b - 0.015, 0.0) * 0.7;
  vec2 v = uv - 0.5;
  c *= 1.0 - dot(v, v) * 0.75;
  c *= vec3(0.86, 1.1, 1.0);
  // Film curve, then grain against banding.
  c = c * (2.51 * c + 0.03) / (c * (2.43 * c + 0.59) + 0.14);
  c = pow(clamp(c, 0.0, 1.0), vec3(1.0 / 2.2));
  c += (hash(gl_FragCoord.xy + fract(time) * 61.0) - 0.5) * 0.022;
  outColor = vec4(c, 1);
}`

type Target = {
  texture: WebGLTexture
  buffer: WebGLFramebuffer
  w: number
  h: number
}

export function startWater(scene: HTMLElement) {
  const canvas = scene.querySelector("canvas")!
  const button = scene.querySelector<HTMLButtonElement>("[data-motion]")!
  const water = scene.querySelector<HTMLElement>(".water")!
  const days = [...scene.querySelectorAll<HTMLElement>(".ripple")]
  const hanging = [...scene.querySelectorAll<HTMLElement>(".hanging")]
  const gl = canvas.getContext("webgl2", { alpha: false, antialias: false })
  if (!gl || days.length === 0) return

  const program = (fragment: string) => {
    const p = gl.createProgram()!
    for (const [type, text] of [
      [gl.VERTEX_SHADER, vertex],
      [gl.FRAGMENT_SHADER, fragment],
    ] as const) {
      const s = gl.createShader(type)!
      gl.shaderSource(s, text)
      gl.compileShader(s)
      gl.attachShader(p, s)
    }
    gl.linkProgram(p)
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) {
      const why = gl.getAttachedShaders(p)!.map((s) => gl.getShaderInfoLog(s))
      throw new Error(`water: ${why.join("\n")}`)
    }
    const at = new Map<string, WebGLUniformLocation | null>()
    return {
      use: () => gl.useProgram(p),
      at: (name: string) => {
        if (!at.has(name)) at.set(name, gl.getUniformLocation(p, name))
        return at.get(name)!
      },
    }
  }
  const draw = program(sceneShader)
  const blur = program(blurShader)
  const lens = program(lensShader)

  const style = getComputedStyle(scene)
  const colour = (token: string) => {
    const hex = style.getPropertyValue(token).trim()
    return [1, 3, 5].map(
      (i) => (parseInt(hex.slice(i, i + 2), 16) / 255) ** 2.2
    )
  }
  const colours = {
    night: colour("--term"),
    blue: colour("--primary"),
    sky: colour("--sky"),
  }

  const target = (): Target => {
    const texture = gl.createTexture()
    const buffer = gl.createFramebuffer()
    gl.bindTexture(gl.TEXTURE_2D, texture)
    for (const wrap of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T])
      gl.texParameteri(gl.TEXTURE_2D, wrap, gl.CLAMP_TO_EDGE)
    for (const filter of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER])
      gl.texParameteri(gl.TEXTURE_2D, filter, gl.LINEAR)
    gl.bindFramebuffer(gl.FRAMEBUFFER, buffer)
    gl.framebufferTexture2D(
      gl.FRAMEBUFFER,
      gl.COLOR_ATTACHMENT0,
      gl.TEXTURE_2D,
      texture,
      0
    )
    return { texture, buffer, w: 0, h: 0 }
  }
  const full = target()
  const [smallA, smallB, tinyA, tinyB] = [
    target(),
    target(),
    target(),
    target(),
  ]
  const resize = (t: Target, w: number, h: number) => {
    t.w = Math.max(1, Math.round(w))
    t.h = Math.max(1, Math.round(h))
    gl.bindTexture(gl.TEXTURE_2D, t.texture)
    gl.texImage2D(
      gl.TEXTURE_2D,
      0,
      gl.RGBA8,
      t.w,
      t.h,
      0,
      gl.RGBA,
      gl.UNSIGNED_BYTE,
      null
    )
  }

  // Where the page put things.
  let quality = 1
  let scale = 1
  let place = {
    w: 0,
    h: 0,
    horizon: 0,
    focal: 0,
    wave: 0,
    foot: 0,
    x: 0,
    big: 0,
  }
  const ripples = new Float32Array(maxRipples * 4)
  const drops = new Float32Array(maxDrops * 4)
  const waves = new Float32Array(maxRipples * 2)
  const lit = days.map(() => 1)
  const measure = () => {
    const box = scene.getBoundingClientRect()
    const horizon = water.getBoundingClientRect().top - box.top
    const [w, h] = [box.width, box.height]
    const wide = Math.min(1, Math.max(0, (w - 390) / 700))
    const focal = 620 + 230 * wide
    const spots = days.map((day) => {
      const r = day.getBoundingClientRect()
      return { x: r.left - box.left, d: r.top - box.top - horizon }
    })
    const last = spots[spots.length - 1]
    place = {
      w,
      h,
      horizon,
      focal,
      wave: (46 + 48 * wide) / last.d,
      foot: horizon + last.d,
      x: last.x,
      big: 22 + 16 * wide,
    }
    spots.forEach(({ x, d }, i) => {
      const rings = Number(days[i].dataset.rings)
      ripples.set([(x - w / 2) / d, focal / d, rings, 1], i * 4)
      // Longer waves far away, or the eye could not count them.
      waves[i * 2 + 1] = place.wave * (1 + 0.6 * (1 - d / last.d))
    })
    hanging.slice(0, maxDrops - 1).forEach((el, i) => {
      const r = el.getBoundingClientRect()
      const later = el.dataset.state === "later"
      drops.set(
        [
          r.left + r.width / 2 - box.left,
          r.top + r.height * 0.58 - box.top,
          r.width * (later ? 0.36 : 0.45),
          later ? 2 : 1,
        ],
        (i + 1) * 4
      )
    })
    // shortcut: at most 1.8 million pixels, and fewer on a slow device.
    scale = Math.min(devicePixelRatio, 2, Math.sqrt(1.8e6 / (w * h))) * quality
    canvas.width = Math.round(w * scale)
    canvas.height = Math.round(h * scale)
    resize(full, canvas.width, canvas.height)
    for (const t of [smallA, smallB])
      resize(t, canvas.width / 4, canvas.height / 4)
    for (const t of [tinyA, tinyB])
      resize(t, canvas.width / 16, canvas.height / 16)
  }

  // The film: far days first, then the drop falls, then the water goes on.
  const landing = 2.1
  days.forEach(
    (_, i) => (waves[i * 2] = i === days.length - 1 ? landing : 0.15 + i * 0.13)
  )
  const height = (t: number) => {
    if (t < landing) return 900 * (1 - (t / landing) ** 2.2) - place.big * 0.4
    const after = t - landing
    const rise = 1 - Math.exp(-after * 1.5)
    return place.big * (-0.4 + 2.15 * rise) + Math.sin(after * 1.1) * 3 * rise
  }

  const pass = (t: Target | null, textures: Target[] = []) => {
    gl.bindFramebuffer(gl.FRAMEBUFFER, t && t.buffer)
    gl.viewport(0, 0, t ? t.w : canvas.width, t ? t.h : canvas.height)
    textures.forEach((x, i) => {
      gl.activeTexture(gl.TEXTURE0 + i)
      gl.bindTexture(gl.TEXTURE_2D, x.texture)
    })
    gl.drawArrays(gl.TRIANGLES, 0, 3)
  }
  const shared = (p: typeof draw, t: number) => {
    p.use()
    gl.uniform2f(p.at("size"), place.w, place.h)
    gl.uniform1f(p.at("scale"), scale)
    gl.uniform1f(p.at("horizon"), place.horizon)
    gl.uniform1f(p.at("time"), t)
  }
  const soften = (from: Target, a: Target, b: Target) => {
    blur.use()
    gl.uniform1i(blur.at("source"), 0)
    gl.uniform2f(blur.at("direction"), from.w / a.w, 1)
    pass(a, [from])
    gl.uniform2f(blur.at("direction"), 1, 0)
    pass(b, [a])
  }
  const render = (t: number) => {
    lit.forEach((v, i) => (ripples[i * 4 + 3] = v))
    drops.set([place.x, place.foot - height(t) - place.big, place.big, 0], 0)
    shared(draw, t)
    gl.uniform1f(draw.at("focal"), place.focal)
    gl.uniform1f(draw.at("light"), place.w * 0.84)
    gl.uniform4fv(draw.at("ripples"), ripples)
    gl.uniform2fv(draw.at("waves"), waves)
    gl.uniform1i(draw.at("rippleCount"), days.length)
    gl.uniform4fv(draw.at("drops"), drops)
    gl.uniform1i(draw.at("dropCount"), Math.min(hanging.length + 1, maxDrops))
    for (const [name, rgb] of Object.entries(colours))
      gl.uniform3fv(draw.at(name), rgb)
    pass(full)
    soften(full, smallA, smallB)
    soften(smallB, tinyA, tinyB)
    shared(lens, t)
    gl.uniform1f(lens.at("focus"), place.foot)
    ;["source", "soft", "softer"].forEach((n, i) => gl.uniform1i(lens.at(n), i))
    pass(null, [full, smallB, tinyB])
  }

  // Motion goes on, so it has a button, and it rests out of sight.
  const still = matchMedia("(prefers-reduced-motion: reduce)")
  let playing = !still.matches
  let visible = true
  let clock = playing ? 0 : 9
  let before = 0
  let frame = 0
  let slow = 0
  const tick = (now: number) => {
    const step = before ? (now - before) / 1000 : 0
    before = now
    clock += Math.min(step, 0.05)
    // Seen as a steady run of late frames, not one hiccup.
    slow = step > 0.028 ? slow + 1 : Math.max(0, slow - 1)
    if (slow > 20 && quality > 0.45) {
      quality *= 0.75
      slow = 0
      measure()
    }
    const target = days.map((d) =>
      d.matches(":has(a:is(:hover, :focus-visible))") ? 2.1 : 1
    )
    target.forEach((v, i) => (lit[i] += (v - lit[i]) * Math.min(1, step * 7)))
    render(clock)
    frame = requestAnimationFrame(tick)
  }
  const update = () => {
    cancelAnimationFrame(frame)
    before = 0
    button.textContent = playing ? "Pause the water" : "Play the water"
    if (playing && visible && !document.hidden)
      frame = requestAnimationFrame(tick)
    else render(clock)
  }

  measure()
  render(clock)
  scene.dataset.drawn = ""
  button.hidden = false
  button.addEventListener("click", () => {
    playing = !playing
    update()
  })
  still.addEventListener("change", () => {
    playing = !still.matches
    if (!playing) clock = Math.max(clock, 9)
    update()
  })
  document.addEventListener("visibilitychange", update)
  new IntersectionObserver(([e]) => {
    visible = e.isIntersecting
    update()
  }).observe(scene)
  new ResizeObserver(() => {
    measure()
    render(clock)
  }).observe(scene)
  canvas.addEventListener("webglcontextlost", () => {
    playing = false
    cancelAnimationFrame(frame)
    delete scene.dataset.drawn
    button.hidden = true
  })
}
