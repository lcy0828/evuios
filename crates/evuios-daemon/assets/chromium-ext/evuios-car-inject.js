(function () {
  'use strict';
  const isTop = window.top === window;
  let lastSeq = 0;

  const pill = document.createElement('button');
  pill.id = 'evuios-return-pill';
  pill.textContent = '← 返回 EvuiOS';
  pill.onclick = function () {
    chrome.runtime.sendMessage({ type: 'close' }, function (res) {
      if (res && res.home) location.href = res.home;
    });
  };

  const shield = document.createElement('div');
  shield.id = 'evuios-drive-lock-shield';
  const badge = document.createElement('div');
  badge.textContent = '这个网页只在停车时显示';
  badge.style.cssText = 'padding:6px 14px;border-radius:8px;background:#2A2012;color:#F59E0B;font-size:15px;font-weight:700;';
  const text = document.createElement('div');
  text.textContent = '挂入 P 挡后自动恢复';
  text.style.cssText = 'font-size:26px;font-weight:700;';
  shield.append(badge, text);

  function mount() {
    if (!isTop || !document.documentElement) return;
    if (!pill.isConnected) document.documentElement.appendChild(pill);
    if (!shield.isConnected) document.documentElement.appendChild(shield);
  }

  // Covers the page and stops playback. Leaving fullscreen matters: a fullscreen video would
  // otherwise be drawn above the shield.
  function setLocked(locked) {
    shield.style.setProperty('display', locked ? 'flex' : 'none', 'important');
    if (!locked) return;
    if (document.fullscreenElement) document.exitFullscreen().catch(function () {});
    document.querySelectorAll('video, audio').forEach(function (m) { if (!m.paused) m.pause(); });
  }

  // Some sites are only meant to be heard on the road.
  let noVideo = false;
  const shows = function (m) { return m instanceof HTMLVideoElement && m.videoWidth > 0; };
  function hideVideo(on) {
    noVideo = on;
    document.documentElement.classList.toggle('evuios-no-video', on);
    if (!on) return;
    if (document.fullscreenElement) document.exitFullscreen().catch(function () {});
    document.querySelectorAll('video').forEach(function (m) { if (shows(m) && !m.paused) m.pause(); });
  }
  ['play', 'loadeddata'].forEach(function (name) {
    document.addEventListener(name, function (e) { if (noVideo && shows(e.target)) e.target.pause(); }, true);
  });

  function dispatchSteeringKey(key) {
    const media = document.querySelector('video, audio');
    if (key === 'play_pause') {
      if (!media) return;
      if (media.paused) media.play().catch(function () {});
      else media.pause();
      return;
    }
    const selector = {
      next: '[aria-label*="下一"], [title*="下一"], .btn-next, .next',
      prev: '[aria-label*="上一"], [title*="上一"], .btn-prev, .prev'
    }[key];
    if (!selector) return;
    const btn = document.querySelector(selector);
    if (btn) btn.click();
    else if (media) media.currentTime = Math.max(0, media.currentTime + (key === 'next' ? 15 : -15));
  }

  function poll() {
    mount();
    try {
      chrome.runtime.sendMessage({ type: 'poll', since: lastSeq }, function (res) {
        // Without an answer everything stays as it is.
        if (chrome.runtime.lastError || !res || !res.ok) return;
        const d = res.data;
        setLocked(d.locked === true);
        hideVideo(d.hide_video === true);
        document.documentElement.style.colorScheme = d.day_mode ? 'light' : 'dark';
        (d.steering_events || []).forEach(function (ev) {
          if (ev.seq <= lastSeq) return;
          lastSeq = ev.seq;
          if (!d.locked) dispatchSteeringKey(ev.key);
        });
      });
    } catch (_) { /* the extension is being replaced */ }
  }

  poll();
  setInterval(poll, 750);
})();
