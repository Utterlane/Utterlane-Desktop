/* The shell owns capture; this view only presents its state. All audio levels here are illustrative. */
window.FloatingHUD = class FloatingHUD {
  constructor(icon, placement) {
    this.sizes = placement?.sizes ?? { compact: { width: 400, height: 0 }, lecture: { width: 540, height: 0 } };
    this.anchor = placement?.anchor;
    this.root = document.createElement('section');
    this.root.id = 'studio-hud';
    this.root.setAttribute('aria-label', 'Floating recording controls');
    const utility = (action, label, glyph) => `<button class="iconbtn" data-act="studio-${action}" aria-label="${label}" title="${label}">${icon(glyph)}</button>`;
    this.root.innerHTML = `<button class="hud-dot" aria-label="Expand floating controls" title="Floating controls · hover to open or drag to move"></button>
      <div class="hud-body"><div class="hud-bar">
        <div class="hud-tools"><button class="hud-grip iconbtn" aria-label="Move floating controls" title="Drag or use arrows to move; Shift + arrows to resize">${icon('grip')}</button>
        <button class="hud-record iconbtn" data-act="studio-toggle"></button></div>
        <div class="hud-wave" title="Sample waveform"><svg aria-hidden="true" viewBox="0 0 252 30" preserveAspectRatio="none"><path></path></svg>
          <button class="hud-mode" data-act="studio-hud-menu"><span></span>${icon('chevron')}</button></div>
        <div class="hud-tools">${utility('recents', 'Recent transcripts', 'history')}${utility('hide', 'Hide controls', 'x')}</div></div>
        <div class="hud-output"><p class="hudcaption"></p><small class="hud-detail muted"></small><div class="hud-extra"></div></div></div>
      ${['n','e','s','w','ne','nw','se','sw'].map(edge => `<span class="hud-edge" aria-hidden="true" data-edge="${edge}"></span>`).join('')}`;
    this.find = selector => this.root.querySelector(selector);
    this.dot = this.find('.hud-dot');
    this.body = this.find('.hud-body');
    this.meter = this.find('.hud-wave path');
    this.collapsed = true;
    this.reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');
    this.onMotion = () => this.updateMeter();
    this.reduceMotion.addEventListener('change', this.onMotion);
    this.installGestures();
    document.body.append(this.root);
  }

  get size() { return this.sizes[this.state.mode === 'Lecture' ? 'lecture' : 'compact']; }

  bounds() {
    const region = document.querySelector('#desk:not([hidden])') || document.querySelector('.bodypane');
    const rect = region.getBoundingClientRect();
    const left = Math.max(0, rect.left), top = Math.max(0, rect.top);
    return { left, top, width: Math.max(1, Math.min(innerWidth, rect.right) - left), height: Math.max(1, Math.min(innerHeight, rect.bottom) - top) };
  }

  position() {
    if (!this.state) return;
    const b = this.bounds();
    this.anchor ??= { x: Math.max(0, (b.width - this.size.width) / (2 * b.width)), y: Math.max(0, (b.height - 100) / b.height) };
    const css = this.root.style;
    css.width = `${Math.min(this.collapsed ? 28 : this.size.width, b.width)}px`;
    css.maxHeight = `${b.height}px`;
    css.minHeight = `${this.collapsed ? 0 : Math.min(this.size.height, b.height)}px`;
    css.left = `${b.left + Math.min(this.anchor.x * b.width, b.width - this.root.offsetWidth)}px`;
    css.top = `${b.top + Math.min(this.anchor.y * b.height, b.height - this.root.offsetHeight)}px`;
    const caption = this.find('.hudcaption');
    caption.scrollTop = caption.scrollHeight;
  }

  move(x, y) {
    const b = this.bounds();
    this.anchor = { x: Math.max(0, Math.min(x - b.left, b.width - this.root.offsetWidth)) / b.width,
      y: Math.max(0, Math.min(y - b.top, b.height - this.root.offsetHeight)) / b.height };
    this.position();
  }

  resize(rect, edge, dx, dy) {
    const b = this.bounds();
    const west = edge.includes('w'), north = edge.includes('n');
    if (west || edge.includes('e')) {
      const available = west ? rect.right - b.left : b.left + b.width - rect.left;
      this.size.width = Math.min(available, Math.max(260, rect.width + (west ? -dx : dx)));
    }
    if (north || edge.includes('s')) {
      const available = north ? rect.bottom - b.top : b.top + b.height - rect.top;
      this.size.height = Math.min(available, Math.max(0, rect.height + (north ? -dy : dy)));
    }
    this.position();
    this.move(west ? rect.right - this.root.offsetWidth : rect.left, north ? rect.bottom - this.root.offsetHeight : rect.top);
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
      else this.move(d.rect.left + dx, d.rect.top + dy);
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
      else this.move(r.left + step[0], r.top + step[1]);
    });
  }

  updateMeter() {
    clearInterval(this.waveTimer);
    if (!this.state?.recording) { this.meter.setAttribute('d', 'M2 15H250'); return; }
    // Match mobile's latest 64 rounded peaks. Feed a bounded sample envelope, never a device microphone.
    const draw = () => {
      const frame = Math.floor((Date.now() - this.state.started) / 90);
      const bars = Array.from({length: 64}, (_, index) => {
        const t = frame + index;
        const amplitude = 1 + 12 * Math.abs(Math.sin(t * .15) * Math.sin(t * 1.97) * Math.cos(t * .057));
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
    caption.textContent = state.caption;
    const detail = this.find('.hud-detail');
    detail.textContent = state.detail;
    detail.hidden = !state.detail;
    if (state.extra !== prev?.extra) this.find('.hud-extra').innerHTML = state.extra;
    if (state.busy || !state.autoCollapse) this.reveal();
    else if (!prev) this.setCollapsed(true);
    else this.scheduleCollapse();
    if (!prev || prev.started !== state.started) this.updateMeter();
    this.position();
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
