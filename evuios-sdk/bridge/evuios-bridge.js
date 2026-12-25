/**
 * EvuiOS Client Bridge SDK v0.2.0 (MIT License)
 * Provides controlled, ledger-backed access to Tesla live telemetry, Tier 1 parked body actions,
 * Tier 2 dynamic-grant privacy data (with parent authorization modal & anonymized dummy fallback),
 * declarative app configuration (`getConfig` / `setConfig`), firewall-checked external fetch,
 * physical steering-wheel media events, and private Unix-socket companion RPC (`/app/<app_id>/api/*`).
 */
(function (global) {
  'use strict';

  const APP_ID = global.__EVUIOS_APP_ID__ || (function () {
    const m = location.pathname.match(/^\/app\/([a-z0-9-]+\.[a-z0-9-]+)\//);
    return m ? m[1] : 'evuios.hub';
  })();

  let lastSteeringSeq = 0;
  const steeringListeners = [];

  async function postJson(url, body) {
    const res = await fetch(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-EvuiOS-App': APP_ID },
      body: JSON.stringify(body || {})
    });
    const data = await res.json().catch(() => ({}));
    return { status: res.status, ok: res.ok, data };
  }

  function askParentPermissionModal(capability, tier) {
    return new Promise((resolve) => {
      if (!global.parent || global.parent === global) {
        return resolve(false);
      }
      const reqId = 'perm_' + Date.now() + '_' + Math.random().toString(16).slice(2);
      function onMsg(ev) {
        if (ev.data && ev.data.type === 'evuios:permission-resolved' && ev.data.reqId === reqId) {
          global.removeEventListener('message', onMsg);
          resolve(true);
        }
      }
      global.addEventListener('message', onMsg);
      global.parent.postMessage({
        type: 'evuios:prompt-permission',
        reqId: reqId,
        app_id: APP_ID,
        capability: capability,
        tier: tier
      }, '*');
      setTimeout(() => {
        global.removeEventListener('message', onMsg);
        resolve(false);
      }, 60000);
    });
  }

  const EvuiOS = {
    appId: APP_ID,

    async getVehicleTelemetry() {
      const res = await fetch('/api/v1/telemetry', { headers: { 'X-EvuiOS-App': APP_ID } });
      return res.json();
    },

    async getConfig() {
      const res = await fetch('/api/v1/app-config?app_id=' + encodeURIComponent(APP_ID), {
        headers: { 'X-EvuiOS-App': APP_ID }
      });
      return res.json();
    },

    async setConfig(valuesPatch) {
      return postJson('/api/v1/app-config', { app_id: APP_ID, values: valuesPatch || {} });
    },

    async requestPrivacyData(capability) {
      let r = await postJson('/api/v1/bridge/privacy', {
        app_id: APP_ID,
        capability,
        foreground: !document.hidden
      });
      if (r.data && r.data.outcome === 'prompt_owner_required') {
        const decided = await askParentPermissionModal(capability, 'tier2_privacy');
        if (decided) {
          r = await postJson('/api/v1/bridge/privacy', {
            app_id: APP_ID,
            capability,
            foreground: !document.hidden
          });
        }
      }
      return r;
    },

    async requestParkedBodyAction(capability, action, params) {
      let r = await postJson('/api/v1/bridge/body-action', {
        app_id: APP_ID,
        capability,
        action: action || '',
        params: params || {},
        foreground: !document.hidden
      });
      if (r.data && r.data.outcome === 'prompt_owner_required') {
        const decided = await askParentPermissionModal(capability, 'tier1_body');
        if (decided) {
          r = await postJson('/api/v1/bridge/body-action', {
            app_id: APP_ID,
            capability,
            action: action || '',
            params: params || {},
            foreground: !document.hidden
          });
        }
      }
      return r;
    },

    async requestLedgerOverride(key, desiredValue) {
      return postJson('/api/v1/bridge/ledger', {
        app_id: APP_ID,
        key,
        desired_value: String(desiredValue)
      });
    },

    async acquireKeepAwakeLease(minutes) {
      return postJson('/api/v1/bridge/keep-awake', {
        app_id: APP_ID,
        minutes: Math.min(Math.max(minutes || 60, 5), 480)
      });
    },

    async setTopCapsule(text) {
      return postJson('/api/v1/bridge/capsule', {
        app_id: APP_ID,
        text: String(text || '').slice(0, 16)
      });
    },

    async fetchExternal(url) {
      return postJson('/api/v1/bridge/fetch', { app_id: APP_ID, url });
    },

    async getSentryEvents() {
      const url = '/api/v1/sentry/events?app_id=' + encodeURIComponent(APP_ID);
      let res = await fetch(url, { headers: { 'X-EvuiOS-App': APP_ID } });
      let data = await res.json().catch(() => ({}));
      if (res.status === 403 && data && data.outcome === 'prompt_owner_required') {
        const decided = await askParentPermissionModal('cap.privacy.usb_readonly', 'tier2_privacy');
        if (decided) {
          res = await fetch(url, { headers: { 'X-EvuiOS-App': APP_ID } });
          data = await res.json().catch(() => ({}));
        }
      }
      return { status: res.status, ok: res.ok, data };
    },

    async wakeNativeConnect() {
      return postJson('/api/v1/native-connect/wake', { app_id: APP_ID });
    },

    async launchExternalFullscreen(url) {
      return postJson('/api/v1/launch-external', { app_id: APP_ID, url });
    },

    onSteeringWheelKey(callback) {
      if (typeof callback === 'function') {
        steeringListeners.push(callback);
      }
    },

    async callCompanion(subpath, options) {
      const clean = String(subpath || '').replace(/^\/+/, '');
      return fetch(`/app/${APP_ID}/api/${clean}`, options);
    }
  };

  setInterval(() => {
    if (!steeringListeners.length) return;
    fetch('/api/v1/telemetry-cors?since=' + lastSteeringSeq)
      .then(r => r.json())
      .then(d => {
        if (Array.isArray(d.steering_events)) {
          d.steering_events.forEach(ev => {
            if (ev.seq > lastSteeringSeq) {
              lastSteeringSeq = ev.seq;
              steeringListeners.forEach(fn => { try { fn(ev.key, ev); } catch (_) {} });
            }
          });
        }
      })
      .catch(() => {});
  }, 600);

  global.EvuiOS = Object.freeze(EvuiOS);
})(window);
