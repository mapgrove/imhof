// Colour editor for imhof layers, shared by the demo pages.
//
// Each class (shadow, highlight) gets a colour and an opacity for its broadest level and for its
// narrowest level; levels in between are interpolated in the style, by the tile's `level` property.
// Nothing is rebuilt: only paint properties change.
//
//   const ed = imhofEditor({ root, maps: [map], ids: { shadow, highlight, background }, levels });
//   ed.apply();          // after a style reload re-adds the layers
(function () {
  const PRESETS = {
    flat:   { name: 'Flat green',  bg: '#a6dc9e', sd: ['#2b6b31', '#1f4f25'], so: [0.12, 0.14], hl: ['#d6f6cc', '#ffffff'], ho: [0.22, 0.28] },
    paper:  { name: 'Paper',       bg: '#f6f5f0', sd: ['#4a4a52', '#26262c'], so: [0.08, 0.1],  hl: ['#ffffff', '#ffffff'], ho: [0.45, 0.6] },
    swiss:  { name: 'Imhof Swiss', bg: '#e8e3cc', sd: ['#6c7aa0', '#2f3466'], so: [0.12, 0.16], hl: ['#fff2b8', '#fffbe8'], ho: [0.3, 0.4] },
    sepia:  { name: 'Sepia',       bg: '#efe2c8', sd: ['#8a6440', '#4a2c14'], so: [0.11, 0.15], hl: ['#fff6e4', '#ffffff'], ho: [0.3, 0.4] },
    night:  { name: 'Night',       bg: '#1d2b33', sd: ['#081016', '#000000'], so: [0.2, 0.26],  hl: ['#6f94aa', '#a8c8da'], ho: [0.1, 0.16] },
    neutral:{ name: 'Neutral (for basemaps)', bg: '#f2efe9', sd: ['#2a3540', '#141c24'], so: [0.1, 0.13], hl: ['#ffffff', '#ffffff'], ho: [0.25, 0.35] },
  };

  const esc = s => String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

  window.imhofEditor = function ({ root, maps, ids, levels, preset = 'flat', storageKey = 'imhof-colours', presets }) {
    const names = presets || Object.keys(PRESETS);
    const hasBg = Boolean(ids.background);
    let s;
    try { s = JSON.parse(localStorage.getItem(storageKey)); } catch { s = null; }
    if (!s || !s.sd) s = structuredClone(PRESETS[preset]);

    const row = (label, key, i) => `<input type="color" data-k="${key}" data-i="${i}" aria-label="${esc(label)}">`;
    const range = (label, key, i) => `<input type="range" min="0" max="0.6" step="0.01" data-k="${key}" data-i="${i}" aria-label="${esc(label)}">`;
    root.innerHTML = `
      <label>Preset <select data-preset aria-label="Colour preset">
        <option value="">Custom</option>
        ${names.map(k => `<option value="${k}">${esc(PRESETS[k].name)}</option>`).join('')}
      </select></label>
      ${hasBg ? `<div class="ed-row"><span>Background</span>${row('Background colour', 'bg', -1)}</div>` : ''}
      <div class="ed-grid">
        <span></span><span class="ed-h">Broadest</span><span class="ed-h">Narrowest</span>
        <span>Shadow</span>${row('Shadow colour, broadest level', 'sd', 0)}${row('Shadow colour, narrowest level', 'sd', 1)}
        <span>opacity</span>${range('Shadow opacity, broadest level', 'so', 0)}${range('Shadow opacity, narrowest level', 'so', 1)}
        <span>Highlight</span>${row('Highlight colour, broadest level', 'hl', 0)}${row('Highlight colour, narrowest level', 'hl', 1)}
        <span>opacity</span>${range('Highlight opacity, broadest level', 'ho', 0)}${range('Highlight opacity, narrowest level', 'ho', 1)}
      </div>
      <div class="ed-actions"><button type="button" data-copy>Copy style JSON</button><span class="ed-msg" aria-live="polite"></span></div>`;

    const pick = root.querySelector('[data-preset]');
    const fields = [...root.querySelectorAll('[data-k]')];

    const ramp = (key, cls) => {
      const n = Math.max(1, (levels()[cls] || 2) - 1);
      return ['interpolate', ['linear'], ['get', 'level'], 0, s[key][0], n, s[key][1]];
    };
    const paint = () => ({
      shadow: { 'fill-color': ramp('sd', 'shadow'), 'fill-opacity': ramp('so', 'shadow') },
      highlight: { 'fill-color': ramp('hl', 'highlight'), 'fill-opacity': ramp('ho', 'highlight') },
    });

    function sync() {
      for (const f of fields) {
        const v = f.dataset.i === '-1' ? s[f.dataset.k] : s[f.dataset.k][+f.dataset.i];
        f.value = v;
        f.title = String(v);
      }
      pick.value = names.find(k => JSON.stringify(strip(PRESETS[k])) === JSON.stringify(strip(s))) || '';
    }
    const strip = p => ({ bg: hasBg ? p.bg : null, sd: p.sd, so: p.so.map(Number), hl: p.hl, ho: p.ho.map(Number) });

    function apply() {
      const p = paint();
      for (const map of maps) {
        for (const cls of ['shadow', 'highlight']) {
          if (!map.getLayer(ids[cls])) continue;
          for (const [k, v] of Object.entries(p[cls])) map.setPaintProperty(ids[cls], k, v);
        }
        if (hasBg && map.getLayer(ids.background)) map.setPaintProperty(ids.background, 'background-color', s.bg);
      }
      try { localStorage.setItem(storageKey, JSON.stringify(s)); } catch { /* storage may be blocked */ }
    }

    pick.addEventListener('change', () => {
      if (!pick.value) return;
      s = structuredClone(PRESETS[pick.value]);
      sync(); apply();
    });
    for (const f of fields) {
      f.addEventListener('input', () => {
        const v = f.type === 'range' ? +f.value : f.value;
        if (f.dataset.i === '-1') s[f.dataset.k] = v; else s[f.dataset.k][+f.dataset.i] = v;
        f.title = String(v);
        pick.value = '';
        apply();
      });
    }
    root.querySelector('[data-copy]').addEventListener('click', async () => {
      const p = paint();
      const layers = ['shadow', 'highlight'].map(cls => ({
        id: `imhof-${cls}`, type: 'fill', source: 'imhof', 'source-layer': 'hillshade',
        filter: ['==', ['get', 'class'], cls], paint: p[cls],
      }));
      if (hasBg) layers.unshift({ id: 'background', type: 'background', paint: { 'background-color': s.bg } });
      const msg = root.querySelector('.ed-msg');
      try { await navigator.clipboard.writeText(JSON.stringify(layers, null, 2)); msg.textContent = 'Copied'; }
      catch { msg.textContent = 'Copy failed'; }
      setTimeout(() => { msg.textContent = ''; }, 1500);
    });

    sync();
    return { apply, paint };
  };
  window.imhofEditor.presets = PRESETS;
})();
