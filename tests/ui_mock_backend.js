// summary: In-memory stand-in for the server API, injected by tests/ui_smoke.py so the frontend can be exercised from a file:// page with no network.
(() => {
  const now = Date.now() / 1000;
  const fs = new Map(), trash = [];
  // ctime runs the other way from mtime, so a creation-date sort is visibly a different order.
  const add = (path, is_dir, content) => fs.set(path, {is_dir, content: content || '', mtime: now - fs.size * 3600, ctime: now - 9e6 + fs.size * 3600});
  for (const d of ['/home', '/home/Documents', '/home/Pictures', '/home/Music', '/home/.config', '/logs']) add(d, true);
  add('/home/notes.txt', false, 'hello world\n'); add('/home/data.json', false, '{"a":1}'); add('/home/.hiddenfile', false, 'x');
  add('/home/bundle.zip', false, 'PK'); add('/home/Documents/letter.docx', false, 'PKdoc'); add('/logs/app.log', false, 'log\n'); add('/home/Documents/readme.md', false, '# Title\n');
  for (const i of [1, 2, 3, 10, 20]) add('/home/Documents/report ' + i + '.txt', false, 'file ' + i);
  add('/home/dos.txt', false, 'one\r\ntwo\r\n');
  for (const n of ['forest', 'sea', 'sunset']) add('/home/Pictures/' + n + '.jpg', false, 'jpegdata');
  add('/home/Live', true); add('/home/Live/IMG_1.JPG', false, 'still'); add('/home/Live/IMG_1.MOV', false, 'motion'); add('/home/Live/Thumbs.db', false, 'junk'); add('/home/Live/clip.mov', false, 'video');
  window.__calls = [];
  // A folder big enough to be drawn a window at a time: date-named photos over four years, plus folders.
  add('/home/Keep', true); add('/home/Locked', true); add('/home/Locked/inner', true);
  add('/home/Huge', true);
  for (let i = 0; i < 20; i++) add('/home/Huge/album ' + i, true);
  for (let i = 0; i < 1200; i++) add('/home/Huge/' + (2021 + Math.floor(i / 300)) + '-' + String(1 + (i % 12)).padStart(2, '0') + '-' + String(1 + (i % 28)).padStart(2, '0') + '--photo ' + i + '.jpg', false, 'x'.repeat(i % 7));
  add('/home/Huge/node_modules', true); add('/home/Huge/__pycache__', true);
  add('/home/Tables', true); add('/home/Tables/people.csv', false, 'name,city,note\n"Silva, Ana",Lisboa,"said ""hi"""\nBo,Porto,\n');
  add('/home/Tables/semi.csv', false, 'a;b\n1;2\n'); add('/home/Tables/blob.bin', false, 'BINARY');
  add('/home/Tables/team.vcf', false, 'BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ana Silva\r\nORG:Acme;Lab\r\nitem1.TEL;TYPE=CELL:+351 900 000 001\r\nEMAIL;TYPE=WORK:ana@example.org\r\nNOTE:line one\\nline two\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:2.1\r\nN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:Jo=C3=A3o;Rui\r\nTEL:123\r\nEND:VCARD\r\n');
  add('/home/Tables/app.log', false, Array.from({length: 400}, (x, i) => 'entry ' + i + (i % 50 === 0 ? ' ERROR boom' : ' ok')).join('\n') + '\n');
  // the 0.13 gaps (R126-R133): a Live Photo and PDFs side by side, in a folder of their own
  add('/home/Gaps', true); add('/home/Gaps/IMG_9.JPG', false, 'still'); add('/home/Gaps/IMG_9.MOV', false, 'motion');
  add('/home/Gaps/manual1.pdf', false, '%PDF-1'); add('/home/Gaps/manual2.pdf', false, '%PDF-2'); add('/home/Gaps/note.txt', false, 'note');
  // the second deep dive's fixes (R134-R163)
  add('/home/mixed.txt', false, 'one\r\ntwo\nthree\r\n'); add('/home/utf16.txt', false, 'hi from utf-16\n');
  add('/home/big.txt', false, Array.from({length: 5000}, (x, i) => 'line ' + i).join('\n') + '\n');
  window.__mockAppend = (p, text) => { fs.get(p).content += text; };
  window.__build = 'mock-1';
  const dates = {'forest.jpg': '2024-03-01T10:00:00', 'sea.jpg': '2022-07-15T09:30:00', 'sunset.jpg': '2023-01-20T18:45:00'};
  const folders = [{path: '/home', label: 'Home Folder', read: true, write: true, delete: true, move: true, exists: true, descendant_permissions: []},
    {path: '/logs', label: 'Logs', read: true, write: false, delete: false, exists: true, descendant_permissions: []},
    // nested entries: a keep-everything folder and a read-only one inside the writable home
    {path: '/home/Keep', label: 'Keep', read: true, write: true, delete: false, exists: true, descendant_permissions: []},
    {path: '/home/Locked', label: 'Locked', read: true, write: false, delete: false, exists: true, descendant_permissions: []}];
  const media = n => /\.(jpg|png)$/i.test(n) ? 'image' : /\.pdf$/i.test(n) ? 'pdf' : /\.mov$/i.test(n) ? 'video' : /\.zip$/.test(n) ? 'archive' : /\.docx$/.test(n) ? 'document' : /\.(txt|md|json|log)$/.test(n) ? 'text' : null;
  const info = p => { const e = fs.get(p), name = p.split('/').pop(); return {name, path: p, is_dir: e.is_dir, size: e.content.length, mtime: e.mtime, ctime: e.ctime || e.mtime, is_link: false, broken: false, media: e.is_dir ? null : media(name)}; };
  const kids = p => [...fs.keys()].filter(k => k.startsWith(p + '/') && !k.slice(p.length + 1).includes('/')).sort();
  const tree = p => [...fs.keys()].filter(k => k === p || k.startsWith(p + '/'));
  const perm = (p, w) => { const f = folders.find(f => p === f.path || p.startsWith(f.path + '/')); if (!f) throw [403, 'outside the allowed folders']; if (w && !f[w]) throw [403, w + ' is not permitted here']; };
  const need = p => { if (!fs.has(p)) throw [404, 'not found']; };
  let favorites = [], pins = [], nextId = 1, headers = {};
  // bookmarks are saved as {add, remove} (R145); a plain list still works
  const applyOps = (cur, b) => Array.isArray(b) ? b : [...cur.filter(x => !(b.remove || []).includes(x)), ...(b.add || []).filter(x => !cur.includes(x))];
  window.__mockFs = fs;
  window.__mockTouch = p => { fs.get(p).mtime += 5; };
  // move / copy with the server's conflict choices (R110)
  const transfer = (b, move) => {
    perm(b.dest_dir, 'write'); need(b.src);
    const name = b.src.split('/').pop(); let to = b.dest_dir + '/' + name; const mode = b.on_conflict || 'error';
    window.__calls.push([move ? 'move' : 'copy', name, mode]);
    if (fs.has(to)) {
      const dir = fs.get(to).is_dir || fs.get(b.src).is_dir;
      if (mode === 'skip') return {status: 'skipped', path: b.src};
      if (mode === 'rename') to = b.dest_dir + '/' + name.replace(/(\.[^.]+)?$/, ' copy$1');
      else if (mode === 'replace' && !dir) { trash.push({id: 'mock' + nextId++, name, original_path: to, deleted_at: now, is_dir: false, size: 1}); fs.delete(to); }
      else throw [409, name + ' already exists in the destination', {conflict: name, is_dir: dir}];
    }
    for (const k of tree(b.src)) { fs.set(to + k.slice(b.src.length), {...fs.get(k)}); if (move) fs.delete(k); }
    return {status: 'ok', path: to, name: to.split('/').pop()};
  };
  const routes = {
    'GET /api/version': () => ({version: 'mock', build: window.__build, features: {encrypt: true, unar: true, office: true, anydoc: true, video: true, heic: true, exif: true}, limits: {walk_seconds: 8}}),
    'POST /api/encrypt': (q, b) => { const src = b.names ? b.path : b.path; const name = (b.names ? src.split('/').pop() + '-selection' : src.split('/').pop().replace(/\.[^.]+$/, '')) + '.crypt.tar'; const dir = b.names ? b.path : b.path.replace(/\/[^/]+$/, ''); if (fs.has(dir + '/' + name)) throw [409, name + ' already exists']; add(dir + '/' + name, false, 'enc'); return {status: 'ok', name}; },
    'POST /api/decrypt': (q, b) => { const out = b.path.replace(/\.crypt\.tar$/, '.restored'); add(out, false, 'x'); return {status: 'ok', name: out.split('/').pop(), is_dir: false}; },
    'GET /api/folders': () => folders,
    'GET /api/favorites': () => favorites,
    'PUT /api/favorites': (q, b) => { window.__calls.push(['favorites', JSON.stringify(b)]); return (favorites = applyOps(favorites, b)); },
    'GET /api/list': q => { window.__calls.push(['list', q.path, q.sort || '', q.desc || '']); perm(q.path); need(q.path); if (q.path === '/home/Music') headers = {'X-Truncated': '1', 'X-Total-Entries': '9000'};
      const all = kids(q.path), stem = p => p.replace(/\.[^.]+$/, '').toLowerCase(), movs = all.filter(p => /\.mov$/i.test(p));
      const pair = p => /\.jpg$/i.test(p) && movs.find(m => stem(m) === stem(p));
      const hidden = new Set(all.map(pair).filter(Boolean));
      return all.filter(p => !hidden.has(p)).map(p => pair(p) ? {...info(p), live_photo: pair(p).split('/').pop()} : info(p)); },
    'GET /api/capture-dates': q => { const body = {path: q.path, dates: q.path === '/home/Pictures' ? dates : {}}; return window.__slowCapture ? new Promise(r => setTimeout(() => r(body), window.__slowCapture)) : body; },
    'POST /api/rotate-image': (q, b) => { need(b.path); window.__calls.push(['rotate', b.path, b.direction]); fs.get(b.path).mtime += 60; return {status: 'ok', orientation: 6, mtime: fs.get(b.path).mtime}; },
    'POST /api/set-capture-date': (q, b) => { need(b.path); window.__calls.push(['date', b]); return {status: 'ok', date: b.date, offset_minutes: b.offset_minutes}; },
    'POST /api/rename-by-date': (q, b) => { const items = b.paths.map(p => { const name = p.split('/').pop(), d = dates[name]; return d ? {path: p, name, new_name: d.slice(0, 10) + '--' + name, capture_time: d, status: 'ready', reason: null} : {path: p, name, new_name: null, capture_time: null, status: 'skipped', reason: 'no capture date in the file'}; });
      if (b.apply) for (const i of items) if (i.status === 'ready') { const to = i.path.replace(/[^/]+$/, i.new_name); fs.set(to, fs.get(i.path)); fs.delete(i.path); i.status = 'renamed'; }
      return {items, renamed: items.filter(i => i.status === 'renamed').length, applied: !!b.apply, batch: b.apply ? '20260101000000-abcdef12' : null}; },
    'GET /api/rename-batches': () => ({batches: []}),
    'POST /api/cleanup-junk': (q, b) => { perm(b.path, 'delete'); const found = tree(b.path).filter(k => /\/(Thumbs\.db|\.DS_Store)$/.test(k)); if (b.apply) for (const k of found) fs.delete(k);
      return {items: found.map(k => ({path: k, name: k.split('/').pop(), is_dir: false, size: 4, depth: 1})), count: found.length, bytes: 4 * found.length, removed: b.apply ? found.length : 0, applied: !!b.apply, truncated: false}; },
    'GET /api/pinned-files': () => pins,
    'PUT /api/pinned-files': (q, b) => (pins = applyOps(pins, b)),
    'GET /api/highlight': q => { need(q.path); const c = fs.get(q.path).content; if (!/\.(json|py|sh)$/.test(q.path)) return {language: null, lines: []}; return {language: 'JSON', lines: c.split('\n').map(l => l ? [['p', l.slice(0, 1)], ['s2', l.slice(1)]] : [])}; },
    'GET /api/search-names': q => { window.__calls.push(['search', q.q, q.sid, q.seq]); const hit = [...fs.keys()].filter(k => k.split('/').pop().toLowerCase().includes(q.q.toLowerCase()) && !/Huge\//.test(k)).map(info); return {matches: hit, truncated: false, timed_out: false}; },
    'GET /api/by-date': q => { window.__calls.push(['bydate', q.field || 'mtime']); return {entries: kids('/home/Documents').map(info), matched: 6, truncated: false, timed_out: false, from: q.from, field: q.field || 'mtime'}; },
    'GET /api/folder-types': q => { window.__calls.push(['foldertypes', q.path]); perm(q.path); need(q.path);
      const folders = {}; for (const c of kids(q.path).filter(k => fs.get(k).is_dir)) folders[c.split('/').pop()] = [...new Set(tree(c).filter(k => !fs.get(k).is_dir).map(k => media(k.split('/').pop())).map(k => k === 'pdf' ? 'document' : k).filter(Boolean))].sort();
      return {path: q.path, folders, truncated: false, timed_out: false}; },
    'GET /api/archive': q => { need(q.path); if (!/\.zip$/.test(q.path)) throw [415, 'not an archive this server can list'];
      return {path: q.path, kind: 'zip', entries: [{name: 'docs', size: null, is_dir: true}, {name: 'docs/a.txt', size: 1000, is_dir: false}, {name: 'b.bin', size: 24, is_dir: false}], count: 3, uncompressed: 1024, truncated: false, partial: false}; },
    'GET /api/recent': q => { window.__calls.push(['recent', q.field || 'mtime']); const e = kids('/home/Documents').map(info); return {entries: e, matched: e.length, truncated: false, timed_out: false}; },
    'GET /api/disk': () => ({total: 250e9, free: 180e9, used: 70e9}),
    'GET /api/read': q => { need(q.path); const all = fs.get(q.path).content; if (/\.bin$/.test(q.path)) throw [415, 'binary file'];
      const max = q.max ? +q.max : 2097152; let start = q.start != null ? Math.min(all.length, +q.start) : q.tail === '1' ? Math.max(0, all.length - max) : 0;
      let c = all.slice(start, start + max); const end = start + c.length;
      if (start > 0 && q.lines === '1') { const cut = c.indexOf('\n') + 1; c = c.slice(cut); start += cut; }
      return {path: q.path, content: c, size: all.length, truncated: all.length > end - start, lossy: false, encoding: /utf16\.txt$/.test(q.path) ? 'utf-16' : 'utf-8', tail: q.tail === '1', mtime: fs.get(q.path).mtime, start, end}; },
    'POST /api/write': (q, b) => { perm(b.path, 'write'); if (b.create && fs.has(b.path)) throw [409, 'exists'];
      if (b.expected_mtime != null && fs.has(b.path) && fs.get(b.path).mtime !== b.expected_mtime) throw [409, 'the file changed on disk since it was opened'];
      fs.set(b.path, {is_dir: false, content: b.content, mtime: Date.now() / 1000 + Math.random()}); return {status: 'ok', path: b.path, mtime: fs.get(b.path).mtime}; },
    'POST /api/copy': (q, b) => transfer(b, false),
    'POST /api/move': (q, b) => transfer(b, true),
    'POST /api/extract': (q, b) => { window.__calls.push(['extract', b.path, !!b.flatten]); const out = b.path.replace(/\.zip$/, '') + (b.flatten ? '-flat' : '-out'); add(out, true); return {status: 'ok', extracted: 2, path: out}; },
    'POST /api/mkdir': (q, b) => { perm(b.path, 'write'); const p = b.path + '/' + b.name; if (fs.has(p)) throw [409, 'exists']; add(p, true); return {status: 'ok', path: p}; },
    'POST /api/rename': (q, b) => { perm(b.path, 'write'); need(b.path); const to = b.path.replace(/[^/]+$/, b.name); if (fs.has(to)) throw [409, 'exists'];
      for (const k of tree(b.path)) { fs.set(to + k.slice(b.path.length), fs.get(k)); fs.delete(k); } return {status: 'ok', path: to, name: b.name}; },
    'DELETE /api/delete': q => { perm(q.path, 'delete'); need(q.path); const id = 'mock' + nextId++; const e = info(q.path);
      trash.push({id, name: e.name, original_path: q.path, deleted_at: Date.now() / 1000, is_dir: e.is_dir, size: e.size}); for (const k of tree(q.path)) fs.delete(k); return {status: 'ok', trashed: id}; },
    'GET /api/trash': () => ({items: [...trash].reverse(), retention_days: 30, total_bytes: 0}),
    'DELETE /api/trash': q => { const n = trash.length; if (q.id) trash.splice(trash.findIndex(t => t.id === q.id), 1); else trash.length = 0; return {status: 'ok', purged: n - trash.length}; },
    'GET /api/meta': q => { need(q.path); return {...info(q.path), atime: now, mode: fs.get(q.path).is_dir ? 'drwxr-xr-x' : '-rw-r--r--', octal: '644', owner: 'demo', group: 'demo', mimetype: null, link_target: null,
      permissions: {read: true, write: true, delete: true}, capture: /forest\.jpg$/.test(q.path) ? {date: '2024-05-01T14:22:10', gps: [38.7223, -9.1393]} : {},
      ...(/forest\.jpg$/.test(q.path) ? {image: {width: 4032, height: 3024, format: 'JPEG', mode: 'RGB', tags: [['Make', 'TestCam'], ['LensModel', 'Wide 26mm'], ['Artist', 'Ana'], ['GPSLatitude', '38° 43′ 20.28″ N']], exif: {Make: 'TestCam'}}} : {}),
      ...(/clip\.mov$/.test(q.path) ? {video: {duration: 83.4, width: 1920, height: 1080, codec: 'hevc', fps: 30, audio: 'aac', bitrate: 12400000}} : {}),
      ...(/sea\.jpg$/.test(q.path) ? {live_video: {name: 'sea.MOV', size: 6, duration: 2.9, width: 1440, height: 1920, codec: 'h264'}} : {})}; },
    'GET /api/raw': q => { need(q.path); if (window.__raw202 > 0) { window.__raw202--; throw [202, 'converting']; } return fs.get(q.path).content; },
    'GET /api/usage': q => { const t = tree(q.path).filter(k => k !== q.path);
      if (q.children === '1') { const rows = kids(q.path).map((p, i) => ({name: p.split('/').pop(), path: p, is_dir: fs.get(p).is_dir, bytes: fs.get(p).is_dir ? 5e6 - i : fs.get(p).content.length, files: 1, dirs: 0, partial: /\/Documents$/.test(p)})).sort((a, b) => b.bytes - a.bytes);
        return {path: q.path, children: rows, bytes: rows.reduce((a, r) => a + r.bytes, 0), files: rows.length, dirs: 0, truncated: rows.some(r => r.partial), disk: {}}; }
      return {path: q.path, bytes: 1234, files: t.filter(k => !fs.get(k).is_dir).length, dirs: t.filter(k => fs.get(k).is_dir).length, truncated: false, disk: {}}; },
  };
  // Every thumbnail is turned away as busy, so the page's retry (only on 503, R230) can be seen.
  routes['GET /api/thumb'] = () => { throw [503, 'busy making other thumbnails, try again in a moment']; };
  window.fetch = async (url, init = {}) => {
    const u = new URL(url), q = Object.fromEntries(u.searchParams), key = (init.method || 'GET') + ' ' + u.pathname;
    let status = 200, body;
    headers = {};
    // A request that never answers, to exercise the page's timeout.
    if (u.pathname === '/api/hang') return new Promise((res, rej) => { if (init.signal) init.signal.addEventListener('abort', () => rej(new DOMException('aborted', 'AbortError'))); });
    try { if (!routes[key]) throw [404, 'mock has no route ' + key]; body = routes[key](q, init.body && typeof init.body === 'string' ? JSON.parse(init.body) : null); if (body && typeof body.then === 'function') body = await body; }
    catch (e) { if (!Array.isArray(e)) throw e; status = e[0]; body = {error: e[1], ...(e[2] || {})}; }
    // A slow server, to see the loading indicators (window.__slow = milliseconds); a stopped request ends early.
    if (window.__slow && /^\/api\/(search|search-names|recent|by-date|usage|checksum|rename-by-date|cleanup-junk|zip-save|extract)$/.test(u.pathname)) {
      await new Promise((res, rej) => { const t = setTimeout(res, window.__slow); if (init.signal) init.signal.addEventListener('abort', () => { clearTimeout(t); rej(new DOMException('aborted', 'AbortError')); }); });
    }
    const hdr = headers;
    return {ok: status < 400, status, redirected: false, headers: {get: k => hdr[k] || null}, json: async () => body, blob: async () => new Blob([typeof body === 'string' ? body : JSON.stringify(body)], {type: 'text/plain'})};
  };
})();
