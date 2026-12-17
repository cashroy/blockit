// block it. popup: one sentence of state, then settings as label rows.
const $ = (id) => document.getElementById(id);
const send = (m) => chrome.runtime.sendMessage(m);
const msg = (t = '') => ($('msg').textContent = t);
if (new URLSearchParams(location.search).get('welcome')) {
  $('welcome').hidden = false;
  document.body.classList.add('page');
}

let st = null;

const STRICT_WHY = {
  relaxed: 'Fewer false blocks. Only clearly explicit content.',
  standard: 'The default. Explicit images, video and text.',
  strict: 'Also suggestive content. Best for children.',
};
const MODE_WHY = {
  self: '"This is wrong" lets a page off at once.',
  parent: '"This is wrong" needs the password or a partner\'s yes.',
};
const plural = (n, one, many = one + 's') => `${n} ${n === 1 ? one : many}`;

function sum(counts) {
  return ['explicit_image', 'explicit_text', 'adult_domain', 'suggestive'].reduce((n, k) => n + (counts?.[k] ?? 0), 0);
}

async function refresh() {
  st = await send({ t: 'status' });
  if (!st) return;
  const s = st.settings;
  const paused = s.paused_until > Date.now();
  $('state').textContent = paused
    ? 'Paused till ' + new Date(s.paused_until).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }) + '.'
    : 'Protection is on.';
  $('pause').hidden = paused;
  $('resume').hidden = !paused;
  const today = sum(st.today);
  const words = st.today.blurred_words ?? 0;
  $('summary').textContent =
    (today ? `${plural(today, 'block')} today, ` : 'Nothing blocked today, ') +
    `${sum(st.total)} in all.` +
    (words ? ` ${plural(words, 'word')} covered today.` : '');
  $('strictness').value = s.strictness;
  $('strict-why').textContent = STRICT_WHY[s.strictness] ?? '';
  $('mode').value = s.mode;
  $('mode-why').textContent = MODE_WHY[s.mode] ?? '';
  $('rm-proof').hidden = !s.hasPassword;
  $('rm-why').textContent = s.hasPassword
    ? 'Needs the password, or an uninstall token from a partner. Your partners are told.'
    : 'Your partners are told. Set a password so this needs it.';
  $('struggling').checked = s.struggling_notice;
  $('pw-wrap').hidden = !s.hasPassword;
  $('pw-old').hidden = !s.hasPassword;
  $('pw-state').textContent = s.hasPassword
    ? 'A password is set. Pausing, loosening and turning partners off need it.'
    : 'No password yet. With one, pausing and loosening need it.';
  $('allow').replaceChildren(
    ...s.allow.map((d) => {
      const li = document.createElement('li');
      const b = document.createElement('button');
      b.textContent = 'Remove';
      b.onclick = () => change('unallow', d);
      li.append(d, b);
      return li;
    }),
  );
  const c = st.cloud;
  $('off-ui').hidden = c.on;
  $('on-ui').hidden = !c.on;
  $('partners').replaceChildren(
    ...(c.partners.length ? c.partners : [{ name: 'No partners yet', role: '' }]).map((p) => {
      const li = document.createElement('li');
      li.textContent = p.role ? `${p.name} (${p.role})` : p.name;
      return li;
    }),
  );
  if (c.problem) msg('Online: ' + c.problem);
  $('ver').textContent = 'v' + st.version;
  const u = st.update;
  $('update').hidden = !u;
  if (u) {
    $('upd-ver').textContent = u.version;
    $('upd-zip').textContent = `blockit-chromebook-${u.version}.zip`;
    $('upd-open').onclick = () => chrome.tabs.create({ url: u.url });
  }
}

async function change(what, value, extra = {}) {
  msg();
  const r = await send({ t: 'change', what, value, password: $('pw').value, ...extra });
  if (r && !r.ok) msg(r.why);
  await refresh();
}

$('pause').onclick = () => change('pause', null, { minutes: 15 });
$('resume').onclick = () => change('resume');
$('strictness').onchange = (e) => change('strictness', e.target.value);
$('mode').onchange = (e) => change('mode', e.target.value);
$('struggling').onchange = (e) => change('struggling_notice', e.target.checked);
$('allow-add').onclick = async () => {
  await change('allow', $('allow-in').value.trim());
  $('allow-in').value = '';
};
$('pw-set').onclick = async () => {
  msg();
  const r = await send({ t: 'setPassword', old: $('pw-old').value, password: $('pw-new').value });
  $('pw-old').value = $('pw-new').value = '';
  msg(r?.ok ? 'Password saved.' : r?.why);
  await refresh();
};
$('online').onclick = async () => {
  msg('Connecting…');
  const r = await send({ t: 'online', on: true, name: $('name').value });
  msg(r?.ok ? '' : r?.why);
  await refresh();
};
$('offline').onclick = async () => {
  const r = await send({ t: 'online', on: false, password: $('pw').value });
  msg(r?.ok ? '' : r?.why);
  await refresh();
};
$('rm').onclick = async () => {
  if (!confirm('Remove block it. from this Chromebook?')) return;
  msg();
  const r = await send({ t: 'remove', proof: $('rm-proof').value });
  $('rm-proof').value = '';
  if (r && !r.ok) msg(r.why);
};
$('pair').onclick = async () => {
  msg();
  const r = await send({ t: 'pairingCode' });
  if (!r?.ok) return msg(r?.why);
  $('code').hidden = false;
  $('code').textContent = r.code;
};
refresh();
