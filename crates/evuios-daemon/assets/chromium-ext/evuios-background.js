'use strict';
const DAEMON = '__DAEMON__';
const HEADERS = { 'X-EvuiOS-Ext-Token': '__TOKEN__' };

chrome.runtime.onMessage.addListener(function (msg, sender, reply) {
  if (msg && msg.type === 'poll') {
    fetch(DAEMON + '/api/v2/ext/poll?since=' + (Number(msg.since) || 0), { headers: HEADERS, cache: 'no-store' })
      .then(function (r) { if (!r.ok) throw new Error(String(r.status)); return r.json(); })
      .then(function (d) { reply({ ok: true, data: d }); }, function () { reply({ ok: false }); });
    return true;
  }
  if (msg && msg.type === 'close') {
    fetch(DAEMON + '/api/v2/ext/close', { method: 'POST', headers: HEADERS })
      .then(function (r) { reply({ ok: r.ok, home: DAEMON + '/' }); }, function () { reply({ ok: false, home: DAEMON + '/' }); });
    return true;
  }
  return false;
});
