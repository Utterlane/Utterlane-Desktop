/* The shell owns capture; this view only presents its state. All audio levels here are illustrative. */
window.FloatingHUD = class FloatingHUD {
  static minWidth = 260;
  static warnings = {
    'no-words': 'No sound detected, please check your microphone or audio capture settings.',
    'low-volume': 'Microphone or captured audio volume is low or silent, please increase volume or get closer to improve transcription quality.'
  };

  constructor(icon, placement) {
    this.sizes = placement?.sizes ?? { compact: { width: 400, height: 0 }, lecture: { width: 540, height: 0 } };
    this.anchor = placement?.anchor;
    this.root = document.createElement('section');
    this.root.id = 'studio-hud';
    this.root.setAttribute('aria-label', 'Floating recording controls');
    this.root.setAttribute('aria-describedby', 'hud-detail');
    const utility = (action, label, glyph) => `<button class="iconbtn" data-act="studio-${action}" aria-label="${label}" title="${label}">${icon(glyph)}</button>`;
    this.root.innerHTML = `<button class="hud-dot" aria-label="Expand floating controls" title="Floating controls · hover to open or drag to move"></button>
      <div class="hud-body"><div class="hud-bar">
        <div class="hud-tools"><button class="hud-grip iconbtn" aria-label="Move floating controls" title="Drag or use arrows to move; Shift + arrows to resize">${icon('grip')}</button>
        <button class="hud-record iconbtn" data-act="studio-toggle"></button></div>
        <div class="hud-wave" title="Sample waveform"><svg aria-hidden="true" viewBox="0 0 252 30" preserveAspectRatio="none"><path></path></svg>
          <button class="hud-mode" data-act="studio-hud-menu"><span></span>${icon('chevron')}</button></div>
        <div class="hud-tools">${utility('recents', 'Recent transcripts', 'history')}<button class="iconbtn" data-go="Settings" aria-label="Settings" title="Settings">${icon('settings')}</button>
          <button class="iconbtn" data-act="restore" aria-label="Show main window" title="Show main window">${icon('window')}</button>${utility('hide', 'Hide controls', 'x')}</div></div>
        <div class="hud-output"><p class="hudcaption"></p><p class="hud-warning" role="status" hidden></p></div>
        <div class="hud-extra"></div>
        <small id="hud-detail" class="hud-detail" role="status"></small></div>
      ${['n','e','s','w','ne','nw','se','sw'].map(edge => `<span class="hud-edge" aria-hidden="true" data-edge="${edge}"></span>`).join('')}`;
    this.find = selector => this.root.querySelector(selector);
    this.dot = this.find('.hud-dot');
    this.body = this.find('.hud-body');
    this.meter = this.find('.hud-wave path');
    this.bar = this.find('.hud-bar');
    this.output = this.find('.hud-output');
    this.extra = this.find('.hud-extra');
    this.collapsed = true;
    this.reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');
    this.onMotion = () => this.updateMeter();
    this.reduceMotion.addEventListener('change', this.onMotion);
    this.installGestures();
    document.body.append(this.root);
  }

  get size() { return this.sizes[this.state.mode === 'Lecture' ? 'lecture' : 'compact']; }

  bounds() {
    const tray = document.querySelector('#desk:not([hidden])');
    const region = tray || document.querySelector('.bodypane');
    const rect = region.getBoundingClientRect();
    const left = Math.max(0, rect.left), top = Math.max(0, rect.top);
    const bottom = tray ? tray.querySelector('footer').getBoundingClientRect().top : rect.bottom;
    return { left, top, width: Math.max(1, Math.min(innerWidth, rect.right) - left), height: Math.max(1, Math.min(innerHeight, bottom) - top) };
  }

  position(origin) {
    if (!this.state) return;
    const b = this.bounds();
    // Keep dimensions in logical pixels; only pointer coordinates and monitor bounds are in viewport pixels.
    const minLineHeight = 40, dotSize = 28;
    const preferredScale = Math.min(300, Math.max(50, Number(this.state.scale) || 100)) / 100;
    // At minimum width allow room for the two caption lines and the longer quality warning without reserving blank output space.
    const minUsableHeight = 200;
    this.scale = Math.min(preferredScale, b.width / FloatingHUD.minWidth, b.height / minUsableHeight);
    const width = Math.min(this.size.width, b.width / this.scale);
    const lineHeight = Math.min(Math.max(minLineHeight, this.size.height), b.height / this.scale);
    const css = this.root.style;
    css.transform = `scale(${this.scale})`;
    css.width = `${this.collapsed ? dotSize : width}px`;
    css.setProperty('--work-height', `${b.height / this.scale}px`);
    css.setProperty('--min-line-height', `${minLineHeight}px`);
    this.bar.style.height = `${lineHeight}px`;

    // Fit the expanded footprint even when only the dot is painted. Both states can then share a center at the work-area edges.
    this.anchor ??= { x: .5, y: Math.max(.5, 1 - 80 / b.height) };
    const halfWidth = width * this.scale / 2;
    const halfLine = (this.collapsed ? lineHeight * this.scale : this.bar.getBoundingClientRect().height) / 2;
    const height = this.collapsed ? halfLine * 2 : this.root.getBoundingClientRect().height;
    const dotRadius = dotSize * this.scale / 2;
    const insetX = this.collapsed ? halfWidth - dotRadius : 0;
    const insetY = this.collapsed ? halfLine - dotRadius : 0;
    const desiredLeft = origin ? origin.x - b.left - insetX : this.anchor.x * b.width - halfWidth;
    const desiredTop = origin ? origin.y - b.top - insetY : this.anchor.y * b.height - halfLine;
    const left = Math.max(0, Math.min(desiredLeft, b.width - 2 * halfWidth));
    const top = Math.max(0, Math.min(desiredTop, b.height - height));
    css.left = `${b.left + left + insetX}px`;
    css.top = `${b.top + top + insetY}px`;
    if (origin) this.anchor = { x: (left + halfWidth) / b.width, y: (top + halfLine) / b.height };
    if (this.extra.childElementCount && !this.collapsed) this.placeChoices(top / this.scale, height / this.scale, b.height / this.scale, minLineHeight);
    const caption = this.find('.hudcaption');
    caption.scrollTop = caption.scrollHeight;
  }

  placeChoices(above, hudHeight, workHeight, controlHeight) {
    const gap = 4;
    let below = workHeight - above - hudHeight;
    let offset = hudHeight;
    // If neither side fits (for instance after a full-height resize), temporarily overlap captions or empty space, keeping the controls clear.
    if (Math.max(above, below) < this.extra.scrollHeight + gap) {
      offset = controlHeight;
      below = workHeight - above - offset;
    }
    const opensAbove = above > below;
    const css = this.extra.style;
    css.top = opensAbove ? 'auto' : `${offset + gap}px`;
    css.bottom = opensAbove ? `calc(100% + ${gap}px)` : 'auto';
    css.maxHeight = `${Math.max(0, (opensAbove ? above : below) - gap)}px`;
  }

  resize(rect, edge, dx, dy) {
    const b = this.bounds();
    const west = edge.includes('w'), north = edge.includes('n');
    if (west || edge.includes('e')) {
      const available = west ? rect.right - b.left : b.left + b.width - rect.left;
      this.size.width = Math.max(FloatingHUD.minWidth, Math.min(available, rect.width + (west ? -dx : dx)) / this.scale);
      this.position();
    }
    if (north || edge.includes('s')) {
      const available = north ? rect.bottom - b.top : b.top + b.height - rect.top;
      const height = Math.min(available, rect.height + (north ? -dy : dy));
      // Store only the user's single-line height. Transient captions must disappear again after Stop.
      this.size.height = Math.max(0, (height - this.output.getBoundingClientRect().height) / this.scale);
      this.position();
    }
    const resized = this.root.getBoundingClientRect();
    this.position({ x: west ? rect.right - resized.width : rect.left, y: north ? rect.bottom - resized.height : rect.top });
  }

  setCollapsed(value) {
    this.collapsed = value;
    this.root.classList.toggle('is-dot', value);
    this.dot.hidden = !value;
    this.body.hidden = value;
    this.position();
  }

  scheduleCollapse(delay = 350) {
    clearTimeout(this.collapseTimer);
    this.collapseTimer = setTimeout(() => {
      if (!this.state.autoCollapse || this.state.busy || this.drag || this.root.matches(':hover') || this.root.querySelector(':focus-visible')) return;
      this.setCollapsed(true);
    }, delay);
  }

  reveal(focus = false) {
    clearTimeout(this.openTimer);
    clearTimeout(this.collapseTimer);
    this.setCollapsed(false);
    if (focus) this.find('.hud-grip').focus({preventScroll: true});
  }

  installGestures() {
    this.root.addEventListener('pointerenter', event => {
      clearTimeout(this.collapseTimer);
      if (this.collapsed && event.pointerType === 'mouse') this.openTimer = setTimeout(() => { if (!this.drag) this.reveal(); }, 230);
    });
    this.root.addEventListener('pointerleave', () => { clearTimeout(this.openTimer); this.scheduleCollapse(); });
    this.dot.addEventListener('click', () => this.reveal(true));
    this.dot.addEventListener('focus', () => { if (this.dot.matches(':focus-visible')) this.reveal(true); });
    this.root.addEventListener('focusout', () => this.scheduleCollapse());
    this.root.addEventListener('pointerdown', event => {
      const target = event.target.closest('.hud-dot,.hud-grip,.hud-edge');
      if (!target || event.button !== 0 || !event.isPrimary) return;
      clearTimeout(this.openTimer);
      this.drag = { id: event.pointerId, rect: this.root.getBoundingClientRect(), x: event.clientX, y: event.clientY, edge: target.dataset.edge, dot: target === this.dot, moved: false };
      this.root.setPointerCapture(event.pointerId);
      event.preventDefault();
    });
    this.root.addEventListener('pointermove', event => {
      const d = this.drag;
      if (!d || event.pointerId !== d.id) return;
      const dx = event.clientX - d.x, dy = event.clientY - d.y;
      if (!d.moved && Math.hypot(dx, dy) < 3) return;
      d.moved = true;
      if (d.edge) this.resize(d.rect, d.edge, dx, dy);
      else this.position({ x: d.rect.left + dx, y: d.rect.top + dy });
    });
    this.root.addEventListener('pointerup', event => {
      if (this.drag?.id === event.pointerId && this.drag.dot && !this.drag.moved) this.reveal();
    });
    this.root.addEventListener('lostpointercapture', () => { this.drag = null; this.scheduleCollapse(); });
    this.root.addEventListener('keydown', event => {
      if (!event.target.matches('.hud-grip,.hud-dot')) return;
      const step = { ArrowUp: [0,-12], ArrowDown: [0,12], ArrowLeft: [-12,0], ArrowRight: [12,0] }[event.key];
      if (!step) return;
      event.preventDefault();
      const r = this.root.getBoundingClientRect();
      if (event.shiftKey) this.resize(r, step[0] ? 'e' : 's', ...step);
      else this.position({ x: r.left + step[0], y: r.top + step[1] });
    });
  }

  updateMeter() {
    clearInterval(this.waveTimer);
    if (!this.state?.recording || this.state.volume === 'silent') { this.meter.setAttribute('d', 'M2 15H250'); return; }
    // Match mobile's latest 64 rounded peaks. Feed a bounded sample envelope, never a device microphone.
    const draw = () => {
      const frame = Math.floor((Date.now() - this.state.started) / 90);
      const range = this.state.volume === 'low' ? 2 : 12;
      const bars = Array.from({length: 64}, (_, index) => {
        const t = frame + index;
        const amplitude = 1 + range * Math.abs(Math.sin(t * .15) * Math.sin(t * 1.97) * Math.cos(t * .057));
        return `M${2 + index * 3.94} ${15 - amplitude}v${2 * amplitude}`;
      });
      this.meter.setAttribute('d', bars.join(''));
    };
    draw();
    if (!this.reduceMotion.matches) this.waveTimer = setInterval(draw, 90);
  }

  update(state) {
    const prev = this.state;
    this.state = state;
    const record = this.find('.hud-record');
    record.title = state.recording ? 'Stop recording' : 'Start recording';
    record.setAttribute('aria-label', record.title);
    record.classList.toggle('is-live', state.recording);
    const mode = this.find('.hud-mode');
    mode.disabled = state.recording;
    mode.setAttribute('aria-expanded', String(state.menu));
    mode.title = state.recording ? 'Recording sample' : 'Choose capture mode';
    mode.querySelector('span').textContent = state.mode;
    mode.querySelector('svg').toggleAttribute('hidden', state.recording);
    const caption = this.find('.hudcaption');
    caption.classList.toggle('lecture-caption', state.mode === 'Lecture');
    caption.hidden = !state.caption;
    if (caption.textContent !== state.caption) caption.textContent = state.caption;
    const warning = this.find('.hud-warning');
    if (prev?.warning !== state.warning) {
      warning.textContent = FloatingHUD.warnings[state.warning] || '';
      warning.hidden = !state.warning;
    }
    const detail = this.find('.hud-detail');
    if (detail.textContent !== state.detail) detail.textContent = state.detail;
    this.find('.hud-wave').title = state.detail ? `Sample waveform · ${state.detail}` : 'Sample waveform';
    if (state.extra !== prev?.extra) this.extra.innerHTML = state.extra;
    if (state.busy || !state.autoCollapse) this.reveal();
    else if (!prev) this.setCollapsed(true);
    else { this.scheduleCollapse(); this.position(); }
    if (!prev || prev.started !== state.started || prev.volume !== state.volume || prev.recording !== state.recording) this.updateMeter();
  }

  remove() {
    clearInterval(this.waveTimer);
    clearTimeout(this.openTimer);
    clearTimeout(this.collapseTimer);
    this.reduceMotion.removeEventListener('change', this.onMotion);
    this.root.remove();
    return { sizes: this.sizes, anchor: this.anchor };
  }
};
