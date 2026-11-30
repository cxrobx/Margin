// The slide in and out. The panel moves inside a transparent window that never
// moves, so the motion is clipped at this display's edge.
//
// Closed, the window is parked rather than hidden: ordered in, fully
// transparent and click-through (Rust's `park`). WebKit stops drawing a hidden
// window, so an open from hidden showed a stale or blank frame (a flicker) and
// then had to paint the whole panel on the slide's first frame, which arrived
// late and halfway in. Parked, the panel rests in place and stays painted; an
// open builds the slide paused at the edge, the window is revealed, and play()
// only moves layers that are already drawn.
export function installPanelMotion(api) {
  if (!api) return;
  const root = document.getElementById('root');
  let motion, animation, restTimer;
  const offscreen = edge => `translateX(${edge === 'left' ? '-' : ''}101%)`;
  const easing = visible => visible ? 'cubic-bezier(.22, 1, .36, 1)' : 'cubic-bezier(.4, 0, .2, 1)';
  const reduced = duration => !duration || matchMedia('(prefers-reduced-motion: reduce)').matches;
  const freeze = () => {
    const transform = getComputedStyle(root).transform;
    animation?.cancel(); animation = null;
    root.style.transform = transform === 'none' ? 'translateX(0)' : transform;
  };
  const finish = id => {
    animation.finished.then(() => {
      if (motion?.id !== id) return;
      root.style.transform = motion.visible ? 'translateX(0)' : motion.offscreen;
      animation.cancel(); animation = null;
      api.panelFinished(id);
    }).catch(() => {}); // Reversing direction cancels the superseded animation.
  };
  // Closed at launch: out of the accessibility tree and focus order while the
  // transparent window holds it, but painted.
  root.dataset.panelMotion = 'closed';
  root.inert = true;

  api.onPanelPrepare(next => {
    clearTimeout(restTimer);
    motion = { ...next, offscreen: offscreen(next.edge), prebuilt: false };
    root.dataset.panelMotion = next.visible ? 'opening' : 'closing';
    root.style.willChange = 'transform';
    if (next.visible) root.inert = false;
    if (next.fromHidden) {
      animation?.cancel(); animation = null;
      if (next.visible && !reduced(next.duration)) {
        root.style.transform = motion.offscreen;
        animation = root.animate([{ transform: motion.offscreen }, { transform: 'translateX(0)' }], { duration: next.duration, easing: easing(true), fill: 'both' });
        animation.pause();
        motion.prebuilt = true;
        // Let the paused slide (the panel at the edge) reach the screen before
        // the window is revealed. Frames stop if the page is ever not drawn.
        let sent = false;
        const send = () => { if (!sent && motion?.id === next.id) { sent = true; api.panelPrepared(next.id); } };
        requestAnimationFrame(send);
        setTimeout(send, 50);
        return;
      }
      root.style.transform = motion.offscreen;
    } else {
      freeze();
    }
    root.getBoundingClientRect();
    api.panelPrepared(next.id);
  });

  api.onPanelStart(id => {
    if (motion?.id !== id) return;
    if (motion.prebuilt && animation) {
      animation.play();
      finish(id);
      return;
    }
    const target = motion.visible ? 'translateX(0)' : motion.offscreen;
    const current = getComputedStyle(root).transform;
    const width = root.clientWidth * 1.01;
    const distance = Math.abs(new DOMMatrixReadOnly(current).m41 - (motion.visible ? 0 : width * (motion.edge === 'left' ? -1 : 1)));
    const duration = motion.duration * Math.min(1, distance / width);
    if (reduced(duration)) {
      root.style.transform = target; api.panelFinished(id); return;
    }
    animation = root.animate([{ transform: current }, { transform: target }], { duration, easing: easing(motion.visible), fill: 'forwards' });
    finish(id);
  });

  api.onPanelSettle(({ id, visible }) => {
    if (motion?.id !== id) return;
    animation?.cancel(); animation = null;
    root.style.transform = visible ? 'translateX(0)' : motion.offscreen;
    root.style.willChange = 'auto';
    root.dataset.panelMotion = visible ? 'open' : 'closed';
    if (!visible) {
      root.inert = true;
      // Rest in place once the window is transparent, so the panel stays painted.
      restTimer = setTimeout(() => { if (root.dataset.panelMotion === 'closed') root.style.transform = 'translateX(0)'; }, 150);
    }
  });
}
