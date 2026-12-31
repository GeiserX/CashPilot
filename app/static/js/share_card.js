// The CashPilotClub share card: a 1200x630 PNG drawn in the browser.
//
// The dashboard's Share button opens it. A sample fleet is the default, and it
// shows no money: an amount we made up would read as what a fleet earns, and
// what services pay changes too often for any such figure to stay true. The
// user's own numbers are an opt-in, and then only as a rounded range of a real
// reading or as percentages, never an exact amount, an account name or a box
// name. The PNG is drawn on a canvas here and saved by the user: nothing is
// sent anywhere.
//
// The layout is kept plain on purpose, so CashPilotClub Desktop and the
// Android app can draw the same card from the same spec (the constants and
// draw() below; the pull request that added this file describes it in words).
(function () {
  'use strict';

  const W = 1200;
  const H = 630;
  const PAD = 72;
  const FONT = "'IBM Plex Sans', system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif";
  const COLORS = {
    skyTop: '#0d0025',
    skyBottom: '#07070c',
    text: '#ededf4',
    muted: '#b0aec3',
    faint: '#8a889f',
    accent: '#fb7185',
    track: '#23233a',
  };
  // One colour per catalog category, from the CashPilotClub mark's sun.
  const CATEGORY_COLORS = {
    bandwidth: '#fb7185',
    depin: '#FF9800',
    mining: '#FFD54F',
    storage: '#AB47BC',
    compute: '#E91E63',
    sensors: '#4FC3F7',
    other: '#8a889f',
  };
  // Range edges in USD. A month's earnings show as the bucket they fall in.
  const EDGES = [0, 5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000];
  // A share smaller than this joins "other", so a tiny earner is not singled out.
  const MIN_SHARE = 5;

  // No range: the sample never shows an amount.
  const SAMPLE = {
    sample: true,
    range: null,
    earners: 12,
    boxes: 3,
    split: [
      { category: 'bandwidth', pct: 45 },
      { category: 'depin', pct: 25 },
      { category: 'mining', pct: 20 },
      { category: 'storage', pct: 10 },
    ],
  };

  // The range a USD amount falls in: {low, high}, high null above the top edge.
  function bucket(usd) {
    const v = Number(usd);
    const amount = Number.isFinite(v) && v > 0 ? v : 0;
    for (let i = 1; i < EDGES.length; i += 1) {
      if (amount < EDGES[i]) return { low: EDGES[i - 1], high: EDGES[i] };
    }
    return { low: EDGES[EDGES.length - 1], high: null };
  }

  // Percentages per category from USD amounts, rounded to 5, small ones merged
  // into "other". Empty when there is nothing to split.
  function split(byCategory) {
    const entries = Object.entries(byCategory || {}).filter(([, v]) => Number.isFinite(v) && v > 0);
    const total = entries.reduce((sum, [, v]) => sum + v, 0);
    if (!(total > 0) || !Number.isFinite(total)) return [];
    const parts = [];
    let other = 0;
    for (const [category, v] of entries) {
      const pct = (v / total) * 100;
      if (pct < MIN_SHARE || !Object.hasOwn(CATEGORY_COLORS, category) || category === 'other') other += pct;
      else parts.push({ category, pct });
    }
    if (other > 0) parts.push({ category: 'other', pct: other });
    // Give every visible category (including a tiny Other) one five-point
    // share. Award the remaining shares to the largest shortfall, so the
    // legend and bar always divide the same 100 percent.
    const rounded = parts.map(p => ({ category: p.category, pct: MIN_SHARE }));
    for (let used = rounded.length * MIN_SHARE; used < 100; used += MIN_SHARE) {
      let best = 0;
      for (let i = 1; i < parts.length; i += 1) {
        if (parts[i].pct - rounded[i].pct > parts[best].pct - rounded[best].pct) best = i;
      }
      rounded[best].pct += MIN_SHARE;
    }
    // Largest first, "other" always last.
    rounded.sort((a, b) => (a.category === 'other') - (b.category === 'other') || b.pct - a.pct);
    return rounded;
  }

  // The card's content. mode: 'sample' | 'range' | 'percent'. real: {monthUsd,
  // earners, boxes, byCategory} from the dashboard; ignored for 'sample'.
  // monthUsd is null before the first reading: then there is no range to draw.
  function model(mode, real) {
    if (mode !== 'range' && mode !== 'percent') return SAMPLE;
    const r = real || {};
    const read = r.monthUsd !== null && r.monthUsd !== undefined;
    return {
      sample: false,
      range: mode === 'range' && read ? bucket(r.monthUsd) : null,
      earners: Math.max(0, Math.round(Number(r.earners) || 0)),
      boxes: Math.max(0, Math.round(Number(r.boxes) || 0)),
      split: split(r.byCategory),
    };
  }

  function roundRect(ctx, x, y, w, h, r) {
    ctx.beginPath();
    ctx.moveTo(x + r, y);
    ctx.arcTo(x + w, y, x + w, y + h, r);
    ctx.arcTo(x + w, y + h, x, y + h, r);
    ctx.arcTo(x, y + h, x, y, r);
    ctx.arcTo(x, y, x + w, y, r);
    ctx.closePath();
  }

  // Draw a model on a 1200x630 canvas context. text: the card's words, already
  // translated: {headline, month, fleet(earners, boxes), sample, tagline,
  // category(c), money(usd), percent(n)}. logo: a loaded Image of the mark, or null.
  function draw(ctx, m, text, logo) {
    ctx.save();
    ctx.textBaseline = 'alphabetic';
    // The layout places text by its left edge. On a right-to-left page the
    // canvas default ("start") would run it off the left side instead.
    ctx.textAlign = 'left';
    const sky = ctx.createLinearGradient(0, 0, 0, H);
    sky.addColorStop(0, COLORS.skyTop);
    sky.addColorStop(1, COLORS.skyBottom);
    ctx.fillStyle = sky;
    ctx.fillRect(0, 0, W, H);

    // Brand row: the mark and the name.
    if (logo) ctx.drawImage(logo, PAD, 56, 88, 88);
    ctx.fillStyle = COLORS.text;
    ctx.font = `700 46px ${FONT}`;
    ctx.fillText('CashPilot Club', PAD + (logo ? 112 : 0), 116);

    if (m.sample) {
      ctx.font = `600 20px ${FONT}`;
      const label = text.sample;
      const w = ctx.measureText(label).width + 36;
      roundRect(ctx, W - PAD - w, 74, w, 44, 22);
      ctx.strokeStyle = COLORS.accent;
      ctx.lineWidth = 2;
      ctx.stroke();
      ctx.fillStyle = COLORS.accent;
      ctx.fillText(label, W - PAD - w + 18, 103);
    }

    ctx.fillStyle = COLORS.muted;
    ctx.font = `400 38px ${FONT}`;
    ctx.fillText(text.headline, PAD, 238);

    const fleet = text.fleet(m.earners, m.boxes);
    if (m.range) {
      const figure = m.range.high == null
        ? `${text.money(m.range.low)}+`
        : `${text.money(m.range.low)}–${text.money(m.range.high)}`;
      ctx.fillStyle = COLORS.text;
      ctx.font = `700 104px ${FONT}`;
      ctx.fillText(figure, PAD, 352);
      const fw = ctx.measureText(figure).width;
      ctx.fillStyle = COLORS.muted;
      ctx.font = `400 38px ${FONT}`;
      ctx.fillText(text.month, PAD + fw + 22, 352);
      ctx.font = `400 32px ${FONT}`;
      ctx.fillText(fleet, PAD, 414);
    } else {
      ctx.fillStyle = COLORS.text;
      const width = W - 2 * PAD;
      let size = 76;
      ctx.font = `700 ${size}px ${FONT}`;
      while (size > 32 && ctx.measureText(fleet).width > width) {
        size -= 4;
        ctx.font = `700 ${size}px ${FONT}`;
      }
      ctx.fillText(fleet, PAD, 340, width);
    }

    // The split: one bar, then its legend.
    const barY = 456;
    const barW = W - 2 * PAD;
    if (m.split.length) {
      const sum = m.split.reduce((s, p) => s + p.pct, 0) || 1;
      let x = PAD;
      ctx.save();
      roundRect(ctx, PAD, barY, barW, 26, 13);
      ctx.clip();
      ctx.fillStyle = COLORS.track;
      ctx.fillRect(PAD, barY, barW, 26);
      m.split.forEach((p) => {
        const w = (p.pct / sum) * barW;
        ctx.fillStyle = CATEGORY_COLORS[p.category] || CATEGORY_COLORS.other;
        ctx.fillRect(x, barY, w, 26);
        x += w;
      });
      ctx.restore();
      let lx = PAD;
      ctx.font = `400 24px ${FONT}`;
      m.split.forEach((p) => {
        const label = `${text.category(p.category)} ${text.percent(p.pct)}`;
        const w = ctx.measureText(label).width;
        if (lx + 26 + w > W - PAD) return;
        ctx.fillStyle = CATEGORY_COLORS[p.category] || CATEGORY_COLORS.other;
        roundRect(ctx, lx, barY + 52, 16, 16, 4);
        ctx.fill();
        ctx.fillStyle = COLORS.muted;
        ctx.fillText(label, lx + 26, barY + 68);
        lx += 26 + w + 34;
      });
    }

    // Footer: where to get it.
    ctx.fillStyle = COLORS.track;
    ctx.fillRect(PAD, H - 92, barW, 2);
    ctx.fillStyle = COLORS.accent;
    ctx.font = `700 30px ${FONT}`;
    ctx.fillText('cashpilot.club', PAD, H - 40);
    ctx.fillStyle = COLORS.faint;
    ctx.font = `400 22px ${FONT}`;
    const tw = ctx.measureText(text.tagline).width;
    ctx.fillText(text.tagline, W - PAD - tw, H - 42);
    ctx.restore();
  }

  window.CPShareCard = { W, H, COLORS, CATEGORY_COLORS, EDGES, SAMPLE, bucket, split, model, draw };
})();
