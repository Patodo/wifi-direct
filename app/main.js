const invoke = window.__TAURI__.core.invoke;
const find = (selector) => document.querySelector(selector);
const list = find('#rules');
const save = find('#save');
const notice = find('#notice');
let snapshot;
let dirty = false;
let busy = false;
let request = 0;

function setNotice(message, kind = '') {
  notice.textContent = message;
  notice.dataset.kind = kind;
}

function updateButtons() {
  save.disabled = !snapshot || Boolean(snapshot.status_error) || busy || !dirty;
  find('#add').disabled = busy;
  for (const control of list.querySelectorAll('input, button')) {
    control.disabled = busy;
  }
}

function markEdited() {
  dirty = true;
  setNotice('保存后，macOS 会请求管理员授权。');
  updateButtons();
}

function showEmpty() {
  if (list.children.length) return;
  const message = document.createElement('p');
  message.className = 'empty';
  message.textContent = '还没有直连规则。';
  list.append(message);
}

function addRow(rule = { domain: '', ip: '' }, pending = true) {
  list.querySelector('.empty')?.remove();
  const row = find('#row').content.firstElementChild.cloneNode(true);
  const domain = row.querySelector('[name=domain]');
  const ip = row.querySelector('[name=ip]');
  const status = row.querySelector('.status');
  domain.value = rule.domain;
  ip.value = rule.ip || '';
  const error = snapshot?.errors[rule.domain];
  const current = snapshot?.uplink;
  const applied = snapshot?.applied_uplink;
  const ready = !pending && !error && current && applied
    && current.interface === applied.interface && current.gateway === applied.gateway;
  status.textContent = pending ? '待保存' : error || (ready ? '已直连' : '等待网关更新');
  status.dataset.kind = pending ? '' : error ? 'error' : ready ? 'ready' : '';
  if (ready && !rule.ip && snapshot.resolved[rule.domain]?.length) {
    const addresses = document.createElement('small');
    addresses.textContent = snapshot.resolved[rule.domain].join('、');
    status.append(addresses);
  }
  row.addEventListener('input', () => {
    status.textContent = '待保存';
    status.dataset.kind = '';
    markEdited();
  });
  row.querySelector('button').addEventListener('click', () => {
    row.remove();
    showEmpty();
    markEdited();
  });
  list.append(row);
  return domain;
}

async function refresh() {
  const id = ++request;
  try {
    const data = await invoke('inspect');
    if (id !== request) return;
    snapshot = data;
    find('#service').textContent = data.installed ? '后台服务已安装' : '首次保存时安装后台服务';
    find('#network-title').textContent = data.uplink ? '当前 Wi-Fi 网关' : '未检测到 Wi-Fi 网关';
    find('#network-detail').textContent = data.uplink ? '网络接口 ' + data.uplink.interface : '连上 Wi-Fi 后自动重试';
    find('#gateway').textContent = data.uplink?.gateway || '';
    if (!dirty) {
      list.replaceChildren();
      for (const rule of data.rules) addRow(rule, false);
      const legacy = data.legacy.filter(old => !data.rules.some(rule => rule.domain === old.domain));
      for (const rule of legacy) addRow(rule);
      if (legacy.length) markEdited();
      showEmpty();
    }
    if (data.status_error || data.errors['']) {
      setNotice(data.status_error || data.errors[''], 'error');
    }
  } catch (error) {
    setNotice(String(error), 'error');
  } finally {
    updateButtons();
  }
}

find('#add').addEventListener('click', () => {
  addRow().focus();
  markEdited();
});

find('#settings').addEventListener('submit', async (event) => {
  event.preventDefault();
  const rules = Array.from(list.querySelectorAll('.rule'), (row) => ({
    domain: row.querySelector('[name=domain]').value.trim().toLowerCase().replace(/\.$/, ''),
    ip: row.querySelector('[name=ip]').value.trim() || null,
  }));
  busy = true;
  updateButtons();
  setNotice('正在保存规则并检查系统路由…');
  try {
    await invoke('save', { rules });
    dirty = false;
    setNotice('规则已保存。');
    await refresh();
  } catch (error) {
    setNotice(String(error), 'error');
  } finally {
    busy = false;
    updateButtons();
  }
});

refresh();
setInterval(() => { if (!busy) refresh(); }, 5000);
