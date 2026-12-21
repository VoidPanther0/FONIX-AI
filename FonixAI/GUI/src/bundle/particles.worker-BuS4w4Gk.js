(function () {
  "use strict";
  let D = 20261004;
  function m() {
    D = (D + 1831565813) | 0;
    let n = Math.imul(D ^ (D >>> 15), 1 | D);
    return (
      (n = (n + Math.imul(n ^ (n >>> 7), 61 | n)) ^ n),
      ((n ^ (n >>> 14)) >>> 0) / 4294967296
    );
  }
  function F() {
    return Math.sqrt(-2 * Math.log(m() + 1e-9)) * Math.cos(6.283185307 * m());
  }
  function x(n, t, o) {
    const s = Math.min(1, Math.max(0, (o - n) / (t - n)));
    return s * s * (3 - 2 * s);
  }
  function w(n, t, o, s, e, c, r, a, h) {
    const i = (n - s) / r,
      u = (t - e) / a,
      l = (o - c) / h,
      g = Math.sqrt(i * i + u * u + l * l),
      b = i / r,
      f = u / a,
      M = l / h,
      p = Math.sqrt(b * b + f * f + M * M) || 1e-6;
    return (g * (g - 1)) / p;
  }
  function X(n, t, o, s, e, c, r, a, h, i) {
    const u = n - s,
      l = t - e,
      g = o - c,
      b = r - s,
      f = a - e,
      M = h - c;
    let p = (u * b + l * f + g * M) / (b * b + f * f + M * M);
    p = p < 0 ? 0 : p > 1 ? 1 : p;
    const d = u - b * p,
      q = l - f * p,
      A = g - M * p;
    return Math.sqrt(d * d + q * q + A * A) - i;
  }
  function k(n, t, o) {
    const s = Math.max(o - Math.abs(n - t), 0) / o;
    return Math.min(n, t) - s * s * o * 0.25;
  }
  function $(n, t, o) {
    return -k(-n, -t, o);
  }
  function o0(n, t, o) {
    const s = Math.abs(n);
    let e = w(n, t, o, 0, 1.645, -0.045, 0.325, 0.385, 0.395);
    return (
      (e = k(e, w(n, t, o, 0, 1.44, 0.05, 0.255, 0.33, 0.29), 0.12)),
      (e = k(e, w(n, t, o, 0, 1.285, 0.02, 0.225, 0.11, 0.22), 0.09)),
      (e = k(e, w(n, t, o, 0, 1.165, 0.125, 0.105, 0.075, 0.095), 0.07)),
      (e = k(e, w(s, t, o, 0.165, 1.465, 0.2, 0.085, 0.06, 0.08), 0.05)),
      (e = k(e, w(n, t, o, 0, 1.615, 0.285, 0.25, 0.06, 0.08), 0.05)),
      (e = k(e, w(n, t, o, 0, 1.465, 0.345, 0.05, 0.11, 0.07), 0.045)),
      (e = $(e, -w(s, t, o, 0.125, 1.545, 0.32, 0.08, 0.045, 0.055), 0.045)),
      (e = k(e, w(s, t, o, 0.325, 1.48, -0.035, 0.042, 0.1, 0.07), 0.035)),
      (e = k(e, w(n, t, o, 0.02, 1.86, 0.05, 0.225, 0.135, 0.3), 0.12)),
      e
    );
  }
  function N(n, t, o, s, e) {
    return n(o / t, 1.25 + (s - 1.25) / t, e / t) * t;
  }
  const B = 0.89,
    v = 0.92;
  function G(n, t, o) {
    const s = Math.abs(n),
      e = k(
        N(o0, B, n, t, o),
        X(n, t, o, 0, 0.98, -0.05, 0, 1.33, -0.01, 0.13),
        0.07,
      );
    let c = X(s, t, o, 0, 1.08, -0.07, 0.58, 0.89, -0.05, 0.11);
    ((c = k(c, w(s, t, o, 0.6, 0.83, -0.03, 0.165, 0.16, 0.165), 0.1)),
      (c = k(
        c,
        X(s, t, o, 0.65, 0.78, -0.04, 0.71, -0.15, -0.05, 0.135),
        0.06,
      )));
    let r = w(n, t, o, 0, 0.63, -0.03, 0.5, 0.4, 0.26);
    return (
      (r = k(r, w(s, t, o, 0.18, 0.7, 0.08, 0.2, 0.13, 0.15), 0.08)),
      (r = k(r, w(n, t, o, 0, 0.12, -0.03, 0.38, 0.62, 0.22), 0.16)),
      k(k(r, c, 0.1), e, 0.1)
    );
  }
  function e0(n, t, o) {
    const s = Math.abs(n);
    let e = w(n, t, o, 0, 1.645, -0.045, 0.31, 0.365, 0.38);
    return (
      (e = k(e, w(n, t, o, 0, 1.445, 0.045, 0.235, 0.31, 0.27), 0.12)),
      (e = k(e, w(n, t, o, 0, 1.3, 0.02, 0.18, 0.1, 0.19), 0.09)),
      (e = k(e, w(n, t, o, 0, 1.19, 0.11, 0.075, 0.065, 0.08), 0.07)),
      (e = k(e, w(s, t, o, 0.15, 1.47, 0.19, 0.08, 0.055, 0.075), 0.05)),
      (e = k(e, w(n, t, o, 0, 1.615, 0.265, 0.22, 0.045, 0.06), 0.05)),
      (e = k(e, w(n, t, o, 0, 1.47, 0.315, 0.038, 0.09, 0.058), 0.04)),
      (e = k(e, w(n, t, o, 0, 1.31, 0.285, 0.06, 0.025, 0.03), 0.03)),
      (e = $(e, -w(s, t, o, 0.115, 1.545, 0.3, 0.075, 0.042, 0.05), 0.045)),
      (e = k(e, w(s, t, o, 0.3, 1.48, -0.035, 0.035, 0.085, 0.06), 0.03)),
      e
    );
  }
  function _(n, t, o) {
    const s = Math.abs(n),
      e = k(
        N(e0, v, n, t, o),
        X(n, t, o, 0, 0.97, -0.045, 0, 1.34, -0.01, 0.1),
        0.07,
      );
    let c = X(s, t, o, 0, 1.07, -0.06, 0.45, 0.93, -0.05, 0.082);
    ((c = k(c, w(s, t, o, 0.48, 0.86, -0.04, 0.125, 0.12, 0.12), 0.09)),
      (c = k(c, X(s, t, o, 0.52, 0.8, -0.04, 0.58, -0.15, -0.05, 0.1), 0.05)));
    let r = w(n, t, o, 0, 0.66, -0.04, 0.4, 0.38, 0.22);
    return (
      (r = k(r, w(s, t, o, 0.15, 0.5, 0.1, 0.15, 0.14, 0.14), 0.09)),
      (r = k(r, w(n, t, o, 0, 0.12, -0.04, 0.31, 0.6, 0.2), 0.16)),
      k(k(r, c, 0.09), e, 0.08)
    );
  }
  function O(n, t, o, s) {
    const c = n(t + 0.003, o, s) - n(t - 0.003, o, s),
      r = n(t, o + 0.003, s) - n(t, o - 0.003, s),
      a = n(t, o, s + 0.003) - n(t, o, s - 0.003),
      h = Math.sqrt(c * c + r * r + a * a) || 1;
    return [c / h, r / h, a / h];
  }
  function Y(n, t, o, s) {
    const e = [];
    let c = 0;
    const r = s || [-1, 2, -0.3, 2.42, -0.55, 1.13];
    for (; e.length < t * 6 && c < t * 120;) {
      c++;
      let a = r[0] + r[1] * m(),
        h = r[2] + r[3] * m(),
        i = r[4] + r[5] * m(),
        u = n(a, h, i);
      if (u > 0.05 || u < -0.05) continue;
      let l = O(n, a, h, i);
      for (let g = 0; g < 2; g++)
        ((a -= l[0] * u), (h -= l[1] * u), (i -= l[2] * u), (u = n(a, h, i)));
      Math.abs(u) > 0.012 ||
        h < -0.24 ||
        ((l = O(n, a, h, i)),
        !(o && !o(a, h, i, l)) && e.push(a, h, i, l[0], l[1], l[2]));
    }
    return e;
  }
  function P(n, t, o) {
    const s = [];
    let e = 0;
    for (; s.length < t * 3 && e < t * 200;) {
      e++;
      const c = -1 + 2 * m(),
        r = -0.2 + 2.32 * m(),
        a = -0.55 + 1.13 * m(),
        h = n(c, r, a);
      h < 0 && h > -o && s.push(c, r, a);
    }
    return s;
  }
  let T = { y: 1.47, sy: 1.545, sx: 0.12 };
  function J(n, t, o, s) {
    const e = Math.max(0, s[2]);
    if (s[2] < -0.15) return 0.03 + 0.04 * m();
    const c = Math.exp(-((n * n) / 0.04 + ((t - T.y) * (t - T.y)) / 0.05)) * e,
      r = Math.exp(-((n * n) / 0.1 + ((t - 0.74) * (t - 0.74)) / 0.1)) * e,
      a = Math.pow(1 - Math.abs(s[2]), 3) * 0.18,
      h = Math.abs(n) - T.sx,
      i = t - T.sy,
      u = 1 - 0.35 * Math.exp(-(h * h + i * i * 2.2) / 0.0035);
    return Math.min(1, (0.06 + e * 0.3 + c * 0.75 + r * 0.4 + a) * u);
  }
  function s0(n, t, o, s) {
    return s[2] > 0.25 && t > 1.12 && t < 1.72 && Math.abs(n) < 0.3 && o > 0.12;
  }
  function y(n, t, o, s) {
    const e = Y(
      t,
      o,
      (c, r, a, h) => s0(c, r, a, h) && !(s && s(c, r, a)),
      [-0.34, 0.68, 1.08, 0.7, 0.05, 0.5],
    );
    for (let c = 0; c < e.length && o > 0; c += 6, o--) {
      const r = [e[c + 3], e[c + 4], e[c + 5]];
      n.push(
        e[c],
        e[c + 1],
        e[c + 2],
        Math.min(1, J(e[c], e[c + 1], e[c + 2], r) * 1.05),
      );
    }
  }
  function K(n, t) {
    return -0.5 + (t + 0.5) * x(-0.6, 0.9, n);
  }
  function z(n, t, o, s) {
    const e = n - s[0],
      c = t - s[1],
      r = o - s[2],
      a = Math.sqrt(e * e + c * c + r * r) || 1;
    return [e / a, c / a, r / a, a];
  }
  class Q {
    a;
    k = 0;
    n;
    extra;
    constructor(t) {
      ((this.a = new Float32Array(t * 4)),
        (this.n = t),
        (this.extra = new Float32Array(t)));
    }
    push(t, o, s, e, c) {
      if (this.k >= this.n) return;
      const r = this.k * 4;
      ((this.a[r] = t),
        (this.a[r + 1] = o),
        (this.a[r + 2] = s),
        (this.a[r + 3] = e),
        (this.extra[this.k] = c || 0),
        this.k++);
    }
  }
  function t0(n, t, o) {
    for (; n.k < n.n;) {
      const s = F() * 0.62 * o,
        e = t + F() * 0.75 * o,
        c = F() * 0.4 * o;
      n.push(s, e, c, 2.05 + m() * 0.3, 0);
    }
  }
  function a0(n) {
    const t = new Q(n),
      o = 1.05,
      s = 0.8;
    let e, c, r, a, h, i;
    const u = Math.round(n * 0.6),
      l = Math.round(n * 0.35);
    for (e = 0; e < u; e++)
      ((c = F()),
        (r = F()),
        (a = F()),
        (h = Math.sqrt(c * c + r * r + a * a) || 1),
        (i = s * (1 + F() * 0.012)),
        t.push((c / h) * i, o + (r / h) * i, (a / h) * i, 0.22 + 0.35 * m()));
    for (e = 0; e < l; e++)
      ((c = F()),
        (r = F()),
        (a = F()),
        (h = Math.sqrt(c * c + r * r + a * a) || 1),
        (i = s * 0.96 * Math.pow(m(), 0.75)),
        t.push(
          (c / h) * i,
          o + (r / h) * i,
          (a / h) * i,
          0.12 + 0.85 * Math.pow(1 - i / s, 2.2),
        ));
    for (; t.k < n;)
      ((c = F()),
        (r = F()),
        (a = F()),
        (h = Math.sqrt(c * c + r * r + a * a) || 1),
        (i = s * (1.1 + m() * 0.7)),
        t.push((c / h) * i, o + (r / h) * i, (a / h) * i, 2.1 + m() * 0.3));
    return t;
  }
  const r0 = 0.04;
  function c0(n, t) {
    for (let o = 0; o < t; o++) {
      const s = o * 4;
      n.a[s] *= 1 + r0 * x(1.1, 0.95, n.a[s + 1]);
    }
  }
  const h0 = 0.5,
    i0 = 0.62;
  function u0(n) {
    return () => {
      n = (n + 1831565813) | 0;
      let t = Math.imul(n ^ (n >>> 15), 1 | n);
      return (
        (t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t),
        ((t ^ (t >>> 14)) >>> 0) / 4294967296
      );
    };
  }
  function l0(n, t, o, s) {
    const e = u0(20261018),
      c = [],
      r = [],
      a = [];
    for (let i = 0; i < o; i++) {
      const u = i * 4,
        l = n.a[u],
        g = n.a[u + 1],
        b = n.a[u + 2];
      if (s(l, g, b)) continue;
      const f = O(t, l, g, b)[2],
        M = x(-0.05, 0.3, f);
      M < 0.01 ||
        (c.push(i),
        r.push(M),
        Math.abs(l) < 0.2 &&
          g > 1.2 &&
          g < 1.65 &&
          f > 0.35 &&
          a.push(n.a[u + 3]));
    }
    if (!a.length) return;
    let h = 0;
    for (const i of a) h += i;
    h /= a.length;
    for (let i = 0; i < c.length; i++) {
      const u = c[i] * 4 + 3,
        l = a[Math.floor(e() * a.length)],
        g = Math.min(i0, h + (l - h) * h0);
      n.a[u] += (g - n.a[u]) * r[i];
    }
  }
  function f0(n) {
    const t = new Q(n),
      o = Math.round(n * 0.72),
      s = Math.round(n * 0.08),
      e = Math.round(n * 0.1),
      c = [0, 1.25 + 0.395 * B, -0.045 * B];
    function r(d, q, A) {
      const C = z(d, q, A, c);
      return C[3] < 0.56 && q > 1.32 && C[1] > K(C[2], 0.38);
    }
    const a = Y(G, o, (d, q) => {
        let A = 1;
        return (
          q < 0.45 && (A *= 0.55),
          Math.abs(d) > 0.55 && q < 0.7 && (A *= 0.75),
          m() < A
        );
      }),
      h = [];
    let i, u, l, g, b, f;
    for (i = 0; i < a.length && t.k < o; i += 6) {
      if (
        ((u = a[i]),
        (l = a[i + 1]),
        (g = a[i + 2]),
        (b = [a[i + 3], a[i + 4], a[i + 5]]),
        (f = J(u, l, g, b)),
        r(u, l, g))
      ) {
        const d = m() * m() * 0.02;
        ((u += b[0] * d),
          (l += b[1] * d),
          (g += b[2] * d),
          (f =
            0.16 +
            0.22 * m() +
            0.3 * Math.max(0, b[1]) * Math.max(0, b[2] + 0.3)),
          h.push(u, l, g, b[0], b[1], b[2]));
      }
      t.push(u, l, g, f);
    }
    (y(t, G, Math.round(n * 0.05), r), l0(t, G, t.k, r));
    let M = t.k + s;
    for (; t.k < M && h.length;) {
      const d = Math.floor((m() * h.length) / 6) * 6,
        q = h[d + 3],
        A = h[d + 4],
        C = h[d + 5];
      let R = -h[d] * 0.25,
        E = 0.3,
        S = -1;
      const I = R * q + E * A + S * C;
      ((R -= I * q), (E -= I * A), (S -= I * C));
      const H = Math.sqrt(R * R + E * E + S * S) || 1,
        L = m() * 0.08,
        j = 0.008 + m() * 0.022;
      t.push(
        h[d] + q * j + (R / H) * L + F() * 0.004,
        h[d + 1] + A * j + (E / H) * L + F() * 0.004,
        h[d + 2] + C * j + (S / H) * L + F() * 0.004,
        0.2 + m() * 0.28 + 0.3 * Math.max(0, A) * Math.max(0, C + 0.3),
      );
    }
    const p = P(G, e, 0.15);
    for (M = t.k + e, i = 0; i < p.length && t.k < M; i += 3)
      t.push(p[i], p[i + 1], p[i + 2], 0.04 + m() * 0.12);
    return (c0(t, t.k), t0(t, 0.95, 1.15), t);
  }
  const W = [0, 1.25 + 0.395 * v, -0.045 * v],
    U = [0.31 * v, 0.365 * v, 0.38 * v],
    M0 = 0.09;
  function p0(n, t, o, s, e, c, r, a, h, i) {
    let u = W[0] + n * (U[0] * 1.07 + 0.02),
      l = W[1] + t * (U[1] * 1.07 + 0.02),
      g = W[2] + o * (U[2] * 1.07 + 0.02);
    const b = x(0, 0.6, o) * x(0.3, 0.8, t);
    let f = s * (0.55 + 0.6 * b),
      M = -0.45,
      p = -0.3 + 0.15 * b;
    const d = f * n + M * t + p * o;
    ((f -= d * n), (M -= d * t), (p -= d * o));
    let q = Math.sqrt(f * f + M * M + p * p) || 1;
    ((f /= q), (M /= q), (p /= q));
    const A = 0.022,
      C = Math.floor(r / A),
      R = [u, l, g],
      E = s * (e ? 0.3 : 0.36);
    for (let S = 0; S < C; S++) {
      ((M -= c ? 0.05 : 0.07),
        l < 1.42 &&
          (c
            ? ((f += s * 0.035), (p -= 0.01))
            : ((f += (E - u) * 0.05), (p += e ? 0.045 : -0.035))),
        (q = Math.sqrt(f * f + M * M + p * p) || 1),
        (f /= q),
        (M /= q),
        (p /= q),
        (u += f * A),
        (l += M * A),
        (g += p * A));
      const I = _(u, l, g) - 0.026;
      if (I < 0) {
        const H = O(_, u, l, g);
        ((u -= H[0] * I), (l -= H[1] * I), (g -= H[2] * I));
        const L = f * H[0] + M * H[1] + p * H[2];
        L < 0 && ((f -= L * H[0]), (M -= L * H[1]), (p -= L * H[2]));
      }
      if ((R.push(u, l, g), l < 0.1)) break;
    }
    for (let S = 1; S < R.length / 3; S++) {
      const I = S * A,
        H = i * x(0.2, 0.85, I / r) * Math.sin((6.283 * I) / h + a);
      ((R[S * 3] += H), (R[S * 3 + 2] += H * 0.3 * s));
    }
    return R;
  }
  function d0() {
    const n = [];
    let t = 0;
    for (; t < 92;) {
      let o = F(),
        s = F(),
        e = F();
      const c = Math.sqrt(o * o + s * s + e * e) || 1;
      if (((o /= c), (s /= c), (e /= c), s < K(e, 0.52) || s > 0.985)) continue;
      t++;
      const r = o * U[0] - M0 < 0 ? -1 : 1,
        a = r < 0 ? (e > -0.55 ? 1 : 0) : e > 0.15 && m() < 0.6 ? 1 : 0,
        h = r > 0 && !a && m() < 0.3 ? 1 : 0,
        i = 1.15 + m() * 0.5 + (a ? 0.1 : 0.2),
        u = m() * 6.283,
        l = 0.28 + m() * 0.12,
        g = 0.028 + m() * 0.03;
      for (let b = 0; b < 11; b++) {
        const f = o + F() * 0.05,
          M = s + F() * 0.05,
          p = e + F() * 0.05,
          d = Math.sqrt(f * f + M * M + p * p) || 1,
          q = p0(
            f / d,
            M / d,
            p / d,
            r,
            a,
            h,
            i * (0.9 + m() * 0.2),
            u + F() * 0.3,
            l,
            g,
          );
        q.length > 9 && n.push({ p: q, front: a, wind: h });
      }
    }
    return n;
  }
  function m0(n) {
    const t = new Q(n),
      o = Math.round(n * 0.54),
      s = Math.round(n * 0.31),
      e = Math.round(n * 0.08);
    function c(b, f, M) {
      const p = z(b, f, M, W);
      return p[3] < 0.52 && f > 1.32 && p[1] > K(p[2], 0.52);
    }
    const r = Y(_, o, (b, f, M) => {
      let p = 1;
      return (
        f < 0.45 && (p *= 0.55),
        Math.abs(b) > 0.45 && f < 0.7 && (p *= 0.75),
        c(b, f, M) && (p *= 0.22),
        m() < p
      );
    });
    let a;
    for (a = 0; a < r.length && t.k < o; a += 6) {
      const b = [r[a + 3], r[a + 4], r[a + 5]];
      t.push(r[a], r[a + 1], r[a + 2], J(r[a], r[a + 1], r[a + 2], b));
    }
    y(t, _, Math.round(n * 0.045), c);
    const h = d0(),
      i = [];
    let u = 0;
    for (a = 0; a < h.length; a++) ((u += h[a].p.length / 3 - 1), i.push(u));
    let l = t.k + s;
    for (; t.k < l;) {
      const b = m() * u;
      let f = 0,
        M = i.length - 1;
      for (; f < M;) {
        const Z = (f + M) >> 1;
        i[Z] < b ? (f = Z + 1) : (M = Z);
      }
      const p = h[f],
        d = p.p,
        q = d.length / 3 - 1,
        A = m() * q,
        C = Math.min(q - 1, Math.floor(A)),
        R = A - C,
        E = C * 3,
        S = d[E] + (d[E + 3] - d[E]) * R,
        I = d[E + 1] + (d[E + 4] - d[E + 1]) * R,
        H = d[E + 2] + (d[E + 5] - d[E + 2]) * R,
        L = (C + R) * 0.022,
        j = x(1.62, 1.86, I) * x(-0.1, 0.25, H) * 0.3,
        b0 =
          (p.front
            ? 0.34 + m() * 0.4
            : p.wind
              ? 0.26 + m() * 0.34
              : 0.12 + m() * 0.2) + j;
      t.push(
        S + F() * 0.0035,
        I + F() * 0.0035,
        H + F() * 0.0035,
        Math.min(1, b0),
        Math.min(1, L / 1.5),
      );
    }
    const g = P(_, e, 0.12);
    for (l = t.k + e, a = 0; a < g.length && t.k < l; a += 3)
      t.push(g[a], g[a + 1], g[a + 2], 0.04 + m() * 0.12);
    return (t0(t, 0.95, 1.1), t);
  }
  function V(n, t, o) {
    const s = n.n,
      e = n.a,
      c = new Uint32Array(s);
    for (let h = 0; h < s; h++) c[h] = h;
    c.sort((h, i) => e[h * 4 + 1] - e[i * 4 + 1]);
    const r = 72,
      a = s / r;
    for (let h = 0; h < r; h++) {
      const i = Math.floor(h * a),
        u = Math.floor((h + 1) * a);
      c.subarray(i, u).sort(
        (g, b) =>
          Math.atan2(e[g * 4] - t, e[g * 4 + 2] - o) -
          Math.atan2(e[b * 4] - t, e[b * 4 + 2] - o),
      );
    }
    return c;
  }
  function g0(n) {
    D = 20261004;
    const t = a0(n);
    T = { y: 1.25 + 0.22 * B, sy: 1.25 + 0.295 * B, sx: 0.12 * B };
    const o = f0(n);
    T = { y: 1.25 + 0.22 * v, sy: 1.25 + 0.295 * v, sx: 0.115 * v };
    const s = m0(n),
      e = V(t, 0, 0),
      c = V(o, 0, 0),
      r = V(s, 0, 0),
      a = new Float32Array(n * 4),
      h = new Float32Array(n * 4),
      i = new Float32Array(n * 4),
      u = new Float32Array(n * 4);
    for (let l = 0; l < n; l++) {
      const g = e[l],
        b = c[l],
        f = r[l],
        M = l * 4;
      for (let d = 0; d < 4; d++)
        ((a[M + d] = t.a[g * 4 + d]),
          (h[M + d] = o.a[b * 4 + d]),
          (i[M + d] = s.a[f * 4 + d]));
      const p = m() < 0.012;
      ((u[M] = m()),
        (u[M + 1] = m()),
        (u[M + 2] = p ? 1.5 + m() * 0.8 : 0.55 + m() * 0.85),
        (u[M + 3] = s.extra[f]));
    }
    return { count: n, core: a, male: h, female: i, rnd: u };
  }
  const n0 = self;
  n0.onmessage = (n) => {
    const t = Math.max(
        2e3,
        Math.min(6e4, Math.floor(Number(n.data?.count) || 0)),
      ),
      o = g0(t);
    n0.postMessage(o, [
      o.core.buffer,
      o.male.buffer,
      o.female.buffer,
      o.rnd.buffer,
    ]);
  };
})();
