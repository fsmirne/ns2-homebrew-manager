const state = {
  catalog: [],
  installed: [],
  config: null,
  selectedCategory: 'All',
  selectedVariants: {},
  mtpDevices: [],
  currentVersion: '',
  eventSource: null,
};

const $ = (id) => document.getElementById(id);

function toast(msg, isError = false) {
  const el = document.createElement('div');
  el.className = 'toast' + (isError ? ' error' : '');
  el.textContent = msg;
  $('toast-container').appendChild(el);
  setTimeout(() => el.remove(), 4000);
}

function appendLog(msg) {
  const box = $('activity-log');
  const ts = new Date().toLocaleTimeString();
  box.textContent += `\n[${ts}] ${msg}`;
  box.scrollTop = box.scrollHeight;
}

function formatBytes(b) {
  if (!b) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB'];
  let i = 0, v = b;
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
  return `${v.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

function escapeHtml(str) {
  return String(str || '').replace(/[&<>"']/g, (c) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
  }[c]));
}

const VALID_SORTS = new Set(['name_asc', 'name_desc', 'updated_desc', 'updated_asc']);

function getSavedSort(key, fallback = 'name_asc') {
  try {
    const v = localStorage.getItem(key);
    return VALID_SORTS.has(v) ? v : fallback;
  } catch (_) {
    return fallback;
  }
}

function saveSort(key, value) {
  try {
    localStorage.setItem(key, value);
  } catch (_) {}
}

function parseDateMs(str) {
  if (!str) return null;
  const ms = Date.parse(str);
  return Number.isNaN(ms) ? null : ms;
}

function compareNames(a, b) {
  return String(a || '').localeCompare(String(b || ''), undefined, {
    sensitivity: 'base',
    numeric: true,
  });
}

function compareApps(aName, aDate, bName, bDate, sortMode) {
  if (sortMode === 'name_desc') {
    return compareNames(bName, aName);
  }
  if (sortMode === 'updated_desc' || sortMode === 'updated_asc') {
    const msA = parseDateMs(aDate);
    const msB = parseDateMs(bDate);
    if (msA === null && msB === null) return compareNames(aName, bName);
    if (msA === null) return 1;
    if (msB === null) return -1;
    if (msA !== msB) {
      return sortMode === 'updated_desc' ? msB - msA : msA - msB;
    }
    return compareNames(aName, bName);
  }
  return compareNames(aName, bName);
}

async function api(path, opts = {}) {
  const res = await fetch(path, opts);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
  return data;
}

function initTabs() {
  document.querySelectorAll('.tab').forEach((btn) => {
    btn.addEventListener('click', () => {
      document.querySelectorAll('.tab').forEach((b) => b.classList.remove('active'));
      document.querySelectorAll('.tab-panel').forEach((p) => p.classList.remove('active'));
      btn.classList.add('active');
      $(`tab-${btn.dataset.tab}`).classList.add('active');
    });
  });
}

function initSSE() {
  if (state.eventSource) {
    try { state.eventSource.close(); } catch (_) {}
  }
  const es = new EventSource('/api/events');
  state.eventSource = es;
  es.onmessage = (ev) => {
    try {
      const data = JSON.parse(ev.data);
      appendLog(data.message);
      if (data.kind === 'self_update_available') {
        loadStatus();
      }
      if (data.current && data.total) {
        $('progress-wrap').classList.remove('hidden');
        const pct = Math.min(100, Math.round((data.current / data.total) * 100));
        $('progress-bar').style.width = `${pct}%`;
        if (data.kind === 'sync_done') {
          setTimeout(() => $('progress-wrap').classList.add('hidden'), 2000);
        }
      }
    } catch (_) {}
  };
}

async function loadStatus() {
  const s = await api('/api/status');
  state.currentVersion = s.version || '';
  const modeLabel = s.direct_sd_mode ? 'Direct SD Mode' : 'PC Library';
  $('status-path').textContent = `v${s.version} • ${modeLabel}: ${s.active_sd_root}`;
  $('stat-installed').textContent = `${s.installed_count} Installed`;

  const selfUpdBtn = $('btn-self-update');
  const su = s.self_update;
  if (su && su.staged) {
    selfUpdBtn.textContent = `Restart Manager (${su.latest_version})`;
    selfUpdBtn.title = `NS2 Homebrew Manager ${su.latest_version} is installed — click to restart now`;
    selfUpdBtn.dataset.staged = '1';
    selfUpdBtn.dataset.latestVersion = su.latest_version || '';
    selfUpdBtn.classList.remove('hidden');
    selfUpdBtn.classList.add('staged');
    selfUpdBtn.disabled = false;
  } else if (su && su.available) {
    selfUpdBtn.textContent = `Update Manager (${su.latest_version})`;
    selfUpdBtn.title = `Click to update NS2 Homebrew Manager from v${s.version} to ${su.latest_version} and restart`;
    selfUpdBtn.dataset.staged = '0';
    selfUpdBtn.dataset.latestVersion = su.latest_version || '';
    selfUpdBtn.classList.remove('hidden', 'staged');
    selfUpdBtn.disabled = false;
  } else {
    selfUpdBtn.dataset.staged = '0';
    selfUpdBtn.classList.add('hidden');
  }

  const updBtn = $('btn-update-all');
  if (s.updates_available > 0) {
    updBtn.textContent = `Update All (${s.updates_available})`;
    updBtn.classList.remove('hidden');
  } else {
    updBtn.classList.add('hidden');
  }

  const banner = $('catalog-banner');
  if (s.catalog_errors && s.catalog_errors.length > 0) {
    banner.textContent = `Using cached/bundled store (remote notice: ${s.catalog_errors.join('; ')})`;
    banner.classList.remove('hidden');
  } else {
    banner.classList.add('hidden');
  }
}

async function loadCatalog() {
  const data = await api('/api/catalog');
  state.catalog = data.apps || [];
  renderCategories();
  renderStore();
}

function renderCategories() {
  const uniqueCats = [...new Set(state.catalog.map((a) => a.category || 'Uncategorized'))].sort(compareNames);
  const cats = ['All', ...uniqueCats];
  const wrap = $('category-pills');
  wrap.innerHTML = '';
  cats.forEach((c) => {
    const b = document.createElement('button');
    b.className = 'pill' + (state.selectedCategory === c ? ' active' : '');
    b.textContent = c;
    b.onclick = () => { state.selectedCategory = c; renderCategories(); renderStore(); };
    wrap.appendChild(b);
  });
}

function selectVariant(groupKey, appId) {
  state.selectedVariants[groupKey] = appId;
  renderStore();
}

function renderStore() {
  const q = $('store-search').value.trim().toLowerCase();
  const statusFilter = $('store-filter-status').value;
  const sortMode = $('store-sort').value;
  const grid = $('store-grid');

  // Group apps that share a fork_group into a single card family
  const groups = [];
  const groupMap = new Map();
  for (const item of state.catalog) {
    const gKey = item.fork_group || '';
    if (gKey) {
      if (!groupMap.has(gKey)) {
        const entry = { groupKey: gKey, variants: [] };
        groupMap.set(gKey, entry);
        groups.push(entry);
      }
      groupMap.get(gKey).variants.push(item);
    } else {
      groups.push({ groupKey: '', variants: [item] });
    }
  }

  // Sort variants inside each group: Official Stable -> Official Pre-release -> Fork Stable -> Fork Pre-release, then newest date
  const variantRank = (v) => (v.is_fork ? 2 : 0) + (v.is_prerelease ? 1 : 0);
  for (const g of groups) {
    if (g.variants.length > 1) {
      g.variants.sort((a, b) => variantRank(a) - variantRank(b) || (b.last_update || '').localeCompare(a.last_update || ''));
    }
  }

  const visibleGroups = groups.filter((g) => {
    const anyMatch = g.variants.some((item) => {
      if (state.selectedCategory !== 'All' && (item.category || 'Uncategorized') !== state.selectedCategory) return false;
      if (q) {
        const hay = `${item.name} ${item.author} ${item.description} ${item.category} ${item.id} ${item.upstream_repo || ''}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    if (!anyMatch) return false;

    const anyInstalled = g.variants.some((v) => v.installed);
    const anyUpdate = g.variants.some((v) => v.update_available);
    if (statusFilter === 'installed' && !anyInstalled) return false;
    if (statusFilter === 'updates' && !anyUpdate) return false;
    if (statusFilter === 'not_installed' && anyInstalled) return false;
    return true;
  });

  if (!visibleGroups.length) {
    grid.innerHTML = `<p class="muted">No homebrew apps match your filter.</p>`;
    return;
  }

  const cards = visibleGroups.map((g) => {
    const isGrouped = g.variants.length > 1;
    let app = g.variants[0];
    if (isGrouped) {
      const chosenId = state.selectedVariants[g.groupKey];
      app = g.variants.find((v) => v.id === chosenId)
        || g.variants.find((v) => v.installed)
        || g.variants.find((v) => !v.is_fork && !v.is_prerelease)
        || g.variants.find((v) => !v.is_fork)
        || g.variants[0];
    }

    const baseTitle = isGrouped
      ? (g.variants.find((v) => !v.is_fork && !v.is_prerelease)?.name
         || g.variants.find((v) => !v.is_fork)?.name
         || app.name)
      : app.name;

    return { g, isGrouped, app, baseTitle };
  });

  cards.sort((a, b) => compareApps(a.baseTitle, a.app.last_update, b.baseTitle, b.app.last_update, sortMode));

  grid.innerHTML = cards.map(({ g, isGrouped, app, baseTitle }) => {
    const initials = (baseTitle || '?').slice(0, 2).toUpperCase();
    const iconHtml = app.icon_url
      ? `<img class="app-icon" src="${escapeHtml(app.icon_url)}" alt="" onerror="this.style.display='none'" />`
      : `<div class="app-icon">${escapeHtml(initials)}</div>`;

    const hasForks = g.variants.some((v) => v.is_fork);
    const hasPrereleases = g.variants.some((v) => v.is_prerelease);

    let badgeHtml = `<span class="badge">${escapeHtml(app.category || 'Uncategorized')}</span>`;
    badgeHtml += `<span class="badge">${escapeHtml(app.version || 'latest')}</span>`;
    if (app.is_prerelease) {
      badgeHtml += `<span class="badge badge-prerelease">Pre-release</span>`;
    }
    if (isGrouped) {
      let groupBadge = `${g.variants.length} forks/variants`;
      if (hasForks && hasPrereleases) {
        groupBadge = `${g.variants.length} releases & forks`;
      } else if (hasPrereleases) {
        groupBadge = 'Pre-release available';
      }
      badgeHtml += `<span class="badge badge-variants">${groupBadge}</span>`;
    }
    if (app.size) badgeHtml += `<span class="badge">${formatBytes(app.size)}</span>`;
    if (app.license) badgeHtml += `<span class="badge">${escapeHtml(app.license)}</span>`;
    const depKeys = Object.keys(app.dependencies || {});
    if (depKeys.length > 0) {
      badgeHtml += `<span class="badge badge-deps" title="Requires: ${escapeHtml(depKeys.join(', '))}">${depKeys.length} dep${depKeys.length === 1 ? '' : 's'}</span>`;
    }
    if (app.update_available) {
      badgeHtml += `<span class="badge badge-update">Update: ${escapeHtml(app.installed_version)} &rarr; ${escapeHtml(app.version)}</span>`;
    } else if (app.installed) {
      badgeHtml += `<span class="badge badge-installed">Installed</span>`;
    }

    let variantPickerHtml = '';
    if (isGrouped) {
      const pickerLabel = hasForks ? 'Select Release / Fork' : 'Select Version';
      const opts = g.variants.map((v) => {
        const tag = v.is_fork
          ? (v.is_prerelease ? 'Fork (Pre-release)' : 'Fork')
          : (v.is_prerelease ? 'Pre-release' : 'Official');
        const cleanName = (v.name || '').replace(/\s*\(Pre-release\)\s*$/i, '');
        const suffix = v.update_available ? ' [Update]' : (v.installed ? ' [Installed]' : '');
        const label = `${tag}: ${cleanName} (${v.version || 'latest'})${suffix}`;
        return `<option value="${escapeHtml(v.id)}" ${v.id === app.id ? 'selected' : ''}>${escapeHtml(label)}</option>`;
      }).join('');
      variantPickerHtml = `
        <div class="variant-picker">
          <label>${pickerLabel}</label>
          <select class="variant-select" onchange="selectVariant('${escapeHtml(g.groupKey)}', this.value)">
            ${opts}
          </select>
        </div>
      `;
    }

    let actionBtn = '';
    if (app.update_available) {
      actionBtn = `<button class="btn btn-accent btn-sm" onclick="installApp('${escapeHtml(app.id)}', this)">Update</button>`;
    } else if (app.installed) {
      actionBtn = `<button class="btn btn-danger btn-sm" onclick="uninstallApp('${escapeHtml(app.id)}', this)">Uninstall</button>`;
    } else if (app.replaces_installed) {
      actionBtn = `<button class="btn btn-accent btn-sm" title="Replaces ${escapeHtml(app.replaces_installed)}" onclick="installApp('${escapeHtml(app.id)}', this)">Switch to this</button>`;
    } else {
      actionBtn = `<button class="btn btn-primary btn-sm" onclick="installApp('${escapeHtml(app.id)}', this)">Install</button>`;
    }

    const detailsBtn = `<button class="btn btn-ghost btn-sm" onclick="openAppModal('${escapeHtml(app.id)}')">Details</button>`;
    const srcLink = app.source
      ? `<a class="btn btn-ghost btn-sm" href="${escapeHtml(app.source)}" target="_blank" rel="noopener">Source</a>`
      : '';

    return `
      <article class="app-card">
        <div class="app-card-top">
          ${iconHtml}
          <div>
            <h3 class="app-title">${escapeHtml(baseTitle)}</h3>
            <div class="app-meta">by ${escapeHtml(app.author || 'Community')} &bull; ${escapeHtml(app.last_update || '')}</div>
          </div>
        </div>
        <div class="badges">${badgeHtml}</div>
        ${variantPickerHtml}
        <p class="app-desc">${escapeHtml(app.description || '')}</p>
        <div class="app-actions">
          ${actionBtn}
          ${detailsBtn}
          ${srcLink}
        </div>
      </article>
    `;
  }).join('');
}

function isDepInstalledInState(depKey) {
  const needle = (depKey || '').toLowerCase();
  return (state.installed || []).some((inst) =>
    (inst.id || '').toLowerCase() === needle || (inst.hpak_id || '').toLowerCase() === needle
  );
}

function openAppModal(id) {
  const app = state.catalog.find((a) => a.id === id);
  if (!app) return;
  const titleWrap = $('modal-app-title-wrap');
  titleWrap.innerHTML = `
    <h3>${escapeHtml(app.name)} <span class="badge">${escapeHtml(app.version || 'latest')}</span></h3>
    <div class="app-meta">by ${escapeHtml(app.author || 'Community')}${app.license ? ` &bull; ${escapeHtml(app.license)}` : ''}${app.last_update ? ` &bull; ${escapeHtml(app.last_update)}` : ''}</div>
  `;

  const sections = [];
  if (app.description) {
    sections.push(`<p style="margin:0;">${escapeHtml(app.description)}</p>`);
  }

  const depEntries = Object.entries(app.dependencies || {});
  if (depEntries.length > 0) {
    const depBadges = depEntries.map(([depKey, ver]) => {
      const ok = isDepInstalledInState(depKey);
      const cls = ok ? 'badge badge-dep-ok' : 'badge badge-dep-missing';
      const status = ok ? 'Installed' : 'Will auto-install';
      return `<span class="${cls}">${escapeHtml(depKey)}${ver ? ` (${escapeHtml(ver)})` : ''} &bull; ${status}</span>`;
    }).join(' ');
    sections.push(`<div><h4 class="modal-section-title">Dependencies</h4><div class="badges">${depBadges}</div></div>`);
  }

  const shots = app.screenshots || [];
  if (shots.length > 0) {
    const imgs = shots.map((url) =>
      `<a href="${escapeHtml(url)}" target="_blank" rel="noopener"><img src="${escapeHtml(url)}" alt="Screenshot" loading="lazy" /></a>`
    ).join('');
    sections.push(`<div><h4 class="modal-section-title">Screenshots</h4><div class="screenshot-grid">${imgs}</div></div>`);
  }

  if (app.video_url) {
    const isDirectVideo = /\.(mp4|webm|ogg)(\?.*)?$/i.test(app.video_url);
    const videoHtml = isDirectVideo
      ? `<video class="modal-video" controls preload="metadata" src="${escapeHtml(app.video_url)}"></video>`
      : `<a class="btn btn-ghost btn-sm" href="${escapeHtml(app.video_url)}" target="_blank" rel="noopener">Watch Gameplay / Demo Video</a>`;
    sections.push(`<div><h4 class="modal-section-title">Video Preview</h4>${videoHtml}</div>`);
  }

  const userDel = app.user_deletions || [];
  if (userDel.length > 0) {
    sections.push(`<div><h4 class="modal-section-title">User Data Paths (optional cleanup on uninstall)</h4><div class="lib-files">${userDel.map((p) => `sd:/${escapeHtml(p)}`).join(', ')}</div></div>`);
  }

  if (app.release_notes) {
    sections.push(`<div><h4 class="modal-section-title">Release Notes &amp; Details</h4><pre class="modal-notes">${escapeHtml(app.release_notes)}</pre></div>`);
  }

  $('modal-app-body').innerHTML = sections.join('') || '<p class="muted">No additional details available.</p>';
  $('app-modal').classList.remove('hidden');
}

function closeAppModal() {
  $('app-modal').classList.add('hidden');
}

let pendingUninstall = null;

function openUninstallModal(id, appName, dependents, userDeletions, btn) {
  pendingUninstall = { id, btn };
  $('uninstall-modal-title').textContent = `Uninstall ${appName}`;
  const parts = [];
  if (dependents.length > 0) {
    parts.push(`<div class="warn-box"><strong>Warning:</strong> The following installed package${dependents.length === 1 ? '' : 's'} depend on this: <strong>${escapeHtml(dependents.join(', '))}</strong>.</div>`);
  }
  if (userDeletions.length > 0) {
    const pathsText = userDeletions.map((p) => `<code>sd:/${escapeHtml(p)}</code>`).join(', ');
    parts.push(`
      <label class="checkbox-row" style="margin: 4px 0;">
        <input type="checkbox" id="chk-delete-user-data" />
        <span>Also delete user data / config folders (${pathsText})</span>
      </label>
    `);
  }
  if (!parts.length) {
    parts.push(`<p style="margin:0;">Are you sure you want to uninstall <strong>${escapeHtml(appName)}</strong>?</p>`);
  }
  $('uninstall-modal-body').innerHTML = parts.join('');
  $('uninstall-modal').classList.remove('hidden');
}

function closeUninstallModal() {
  $('uninstall-modal').classList.add('hidden');
  pendingUninstall = null;
}

async function performUninstall(id, deleteUserData, btn) {
  if (btn) btn.disabled = true;
  try {
    await api('/api/uninstall', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id, delete_user_data: Boolean(deleteUserData) }),
    });
    toast(`Uninstalled ${id}`);
    await refreshAll();
  } catch (e) {
    toast(e.message, true);
    if (btn) btn.disabled = false;
  }
}

async function installApp(id, btn) {
  const prev = btn.textContent;
  btn.disabled = true;
  btn.textContent = 'Downloading...';
  try {
    const res = await api('/api/install', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id, install_dependencies: true }),
    });
    const depMsg = (res.installed_dependencies && res.installed_dependencies.length > 0)
      ? ` (+ deps: ${res.installed_dependencies.join(', ')})`
      : '';
    toast(`Installed ${id}${depMsg}`);
    if (res.unresolved_dependencies && res.unresolved_dependencies.length > 0) {
      toast(`Unresolved dependencies: ${res.unresolved_dependencies.join(', ')}`, true);
    }
    await refreshAll();
  } catch (e) {
    toast(e.message, true);
    btn.disabled = false;
    btn.textContent = prev;
  }
}

async function uninstallApp(id, btn) {
  const inst = (state.installed || []).find((a) => a.id === id);
  const dependents = (state.dependents && state.dependents[id]) || [];
  const userDeletions = (inst && inst.user_deletions) || [];
  if (dependents.length > 0 || userDeletions.length > 0) {
    openUninstallModal(id, inst ? inst.name : id, dependents, userDeletions, btn);
    return;
  }
  await performUninstall(id, false, btn);
}

async function loadLibrary() {
  const data = await api('/api/installed');
  state.installed = data.apps || [];
  state.dependents = data.dependents || {};
  renderLibrary();
}

function renderLibrary() {
  const wrap = $('library-list');
  if (!state.installed.length) {
    wrap.innerHTML = `<p class="muted">No homebrew installed in your library yet. Browse the Homebrew Store or drop an .nro/.zip above.</p>`;
    return;
  }
  const sortMode = $('library-sort').value;
  const sorted = [...state.installed].sort((a, b) =>
    compareApps(a.name, a.last_update || a.installed_at, b.name, b.last_update || b.installed_at, sortMode)
  );
  wrap.innerHTML = sorted.map((app) => {
    const srcBtn = app.source
      ? `<a class="btn btn-ghost btn-sm" href="${escapeHtml(app.source)}" target="_blank" rel="noopener">Source</a>`
      : '';
    const updatedBadge = app.last_update
      ? `<span class="badge">Updated ${escapeHtml(app.last_update)}</span>`
      : '';
    return `
      <div class="lib-row">
        <div>
          <strong>${escapeHtml(app.name)}</strong>
          <span class="badge">${escapeHtml(app.version)}</span>
          ${app.is_prerelease ? '<span class="badge badge-prerelease">Pre-release</span>' : ''}
          <span class="badge">${escapeHtml(app.category)}</span>
          ${updatedBadge}
          <div class="lib-files">${(app.files || []).slice(0, 4).map(escapeHtml).join(', ')}${(app.files || []).length > 4 ? ` (+${app.files.length - 4} more)` : ''}</div>
        </div>
        <div class="lib-actions">
          ${srcBtn}
          <button class="btn btn-danger btn-sm" onclick="uninstallApp('${escapeHtml(app.id)}', this)">Uninstall</button>
        </div>
      </div>
    `;
  }).join('');
}

async function uploadFile(file) {
  const fd = new FormData();
  fd.append('file', file);
  try {
    const res = await api('/api/upload', { method: 'POST', body: fd });
    toast(`Imported ${res.app.name}`);
    await refreshAll();
  } catch (e) {
    toast(e.message, true);
  }
}

function updateSdSyncButtons() {
  const hasPath = $('sd-path-input').value.trim().length > 0;
  $('btn-sd-preview').disabled = !hasPath;
  $('btn-sd-sync').disabled = !hasPath;
}

function selectDrivePath(path) {
  $('sd-path-input').value = path;
  updateSdSyncButtons();
}

async function scanDrives() {
  const wrap = $('detected-drives');
  wrap.innerHTML = `<span class="muted">Scanning drives...</span>`;
  try {
    const data = await api('/api/drives');
    const drives = data.drives || [];
    if (!drives.length) {
      wrap.innerHTML = `<span class="muted">No removable SD cards detected. Insert your microSD card or type a path below.</span>`;
      return;
    }
    wrap.innerHTML = drives.map((d) => `
      <div class="drive-item" onclick="selectDrivePath('${escapeHtml(d.path.replace(/\\/g, '\\\\'))}')">
        <div>
          <strong>${escapeHtml(d.label)}</strong> <code>${escapeHtml(d.path)}</code>
        </div>
        <div>
          ${d.has_switch_layout ? '<span class="badge badge-installed">Switch SD Layout</span>' : '<span class="badge">Removable</span>'}
        </div>
      </div>
    `).join('');
  } catch (e) {
    wrap.innerHTML = `<span class="muted">${escapeHtml(e.message)}</span>`;
  }
}

async function runSdSync(dryRun) {
  const target_dir = $('sd-path-input').value.trim();
  if (!target_dir) return toast('Enter or select an SD card directory first.', true);
  appendLog(`${dryRun ? '[Dry Run]' : 'Starting'} SD Card sync to ${target_dir}...`);
  try {
    const res = await api('/api/sync/sd', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ target_dir, dry_run: dryRun }),
    });
    const s = res.summary;
    toast(`${dryRun ? 'Preview' : 'SD Sync'}: ${s.copied} to copy (${formatBytes(s.bytes_transferred)}), ${s.skipped} unchanged, ${s.deleted} removed`);
  } catch (e) {
    toast(e.message, true);
    appendLog(`ERROR: ${e.message}`);
  }
}

function setMtpSyncEnabled(enabled) {
  $('btn-mtp-preview').disabled = !enabled;
  $('btn-mtp-sync').disabled = !enabled;
}

async function scanMtp() {
  const devSel = $('mtp-device-select');
  const stoSel = $('mtp-storage-select');
  setMtpSyncEnabled(false);
  devSel.innerHTML = `<option value="">Scanning MTP devices...</option>`;
  try {
    const data = await api('/api/mtp/devices');
    state.mtpDevices = data.devices || [];
    if (!state.mtpDevices.length) {
      devSel.innerHTML = `<option value="">No MTP devices found — launch Kai-MTP / OunceMTP on Switch 2</option>`;
      stoSel.innerHTML = `<option value="">No storage</option>`;
      $('mtp-browser').classList.add('hidden');
      setMtpSyncEnabled(false);
      return;
    }
    devSel.innerHTML = state.mtpDevices.map((d, i) =>
      `<option value="${i}">${escapeHtml(d.name)}${d.manufacturer ? ' (' + escapeHtml(d.manufacturer) + ')' : ''}</option>`
    ).join('');
    populateMtpStorages(0);
    toast(`Found ${state.mtpDevices.length} MTP device(s)`);
  } catch (e) {
    setMtpSyncEnabled(false);
    toast(e.message, true);
  }
}

function populateMtpStorages(devIndex) {
  const stoSel = $('mtp-storage-select');
  const dev = state.mtpDevices[devIndex];
  if (!dev || !dev.storages.length) {
    stoSel.innerHTML = `<option value="">No storages exposed by device</option>`;
    $('mtp-browser').classList.add('hidden');
    setMtpSyncEnabled(false);
    return;
  }
  stoSel.innerHTML = dev.storages.map((s) => {
    const cap = s.total_bytes ? ` (${formatBytes(s.free_bytes)} free / ${formatBytes(s.total_bytes)})` : '';
    return `<option value="${escapeHtml(s.id)}">${escapeHtml(s.name)}${cap}</option>`;
  }).join('');
  $('mtp-browser').classList.remove('hidden');
  setMtpSyncEnabled(true);
  browseMtpRoot();
}

async function browseMtpRoot() {
  const dev = state.mtpDevices[Number($('mtp-device-select').value)];
  const storageId = $('mtp-storage-select').value;
  if (!dev || !storageId) return;
  const list = $('mtp-entries');
  list.innerHTML = `<li>Loading...</li>`;
  try {
    const data = await api(`/api/mtp/browse?device_id=${encodeURIComponent(dev.id)}&parent_id=${encodeURIComponent(storageId)}`);
    const entries = data.entries || [];
    list.innerHTML = entries.length
      ? entries.map((e) => `<li><span>${e.is_dir ? '📁' : '📄'} ${escapeHtml(e.name)}</span><span>${e.is_dir ? '' : formatBytes(e.size)}</span></li>`).join('')
      : `<li>Empty storage</li>`;
  } catch (e) {
    list.innerHTML = `<li>${escapeHtml(e.message)}</li>`;
  }
}

async function runMtpSync(dryRun) {
  const dev = state.mtpDevices[Number($('mtp-device-select').value)];
  const storageId = $('mtp-storage-select').value;
  if (!dev || !storageId) return toast('Scan and select a connected Switch 2 MTP device first.', true);
  appendLog(`${dryRun ? '[Dry Run]' : 'Starting'} MTP sync to ${dev.name}...`);
  try {
    const res = await api('/api/sync/mtp', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ device_id: dev.id, storage_id: storageId, dry_run: dryRun }),
    });
    const s = res.summary;
    toast(`${dryRun ? 'MTP Preview' : 'MTP Sync'}: ${s.copied} transferred (${formatBytes(s.bytes_transferred)}), ${s.skipped} unchanged, ${s.deleted} removed`);
  } catch (e) {
    toast(e.message, true);
    appendLog(`ERROR: ${e.message}`);
  }
}

async function loadConfig() {
  const cfg = await api('/api/config');
  state.config = cfg;
  $('cfg-library-dir').value = cfg.library_dir || '';
  $('cfg-sd-dir').value = cfg.sd_target_dir || '';
  $('sd-path-input').value = cfg.sd_target_dir || '';
  updateSdSyncButtons();
  $('cfg-direct-sd').checked = !!cfg.direct_sd_mode;
  $('cfg-prune').checked = !!cfg.prune_uninstalled_on_sync;
  renderSources();
}

function renderSources() {
  const list = $('sources-list');
  const sources = (state.config && state.config.sources) || [];
  list.innerHTML = sources.map((s, idx) => `
    <div class="source-row">
      <div>
        <strong>${escapeHtml(s.name)}</strong>
        <div class="muted">${escapeHtml(s.url)}</div>
      </div>
      <div class="btn-row" style="margin:0">
        <button class="btn btn-sm btn-danger" onclick="removeSource(${idx})">Remove</button>
      </div>
    </div>
  `).join('');
}

async function saveConfig() {
  state.config.sd_target_dir = $('cfg-sd-dir').value.trim();
  state.config.direct_sd_mode = $('cfg-direct-sd').checked;
  state.config.prune_uninstalled_on_sync = $('cfg-prune').checked;
  await api('/api/config', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(state.config),
  });
  $('sd-path-input').value = state.config.sd_target_dir;
  updateSdSyncButtons();
  toast('Settings saved');
  await loadStatus();
}

async function removeSource(idx) {
  state.config.sources.splice(idx, 1);
  await saveConfig();
  renderSources();
}

async function addSource() {
  const name = $('new-source-name').value.trim();
  const url = $('new-source-url').value.trim();
  if (!name || !url) return toast('Enter both repository name and URL', true);
  state.config.sources.push({
    id: name.toLowerCase().replace(/[^a-z0-9]+/g, '-'),
    name,
    url,
    enabled: true,
  });
  $('new-source-name').value = '';
  $('new-source-url').value = '';
  await saveConfig();
  renderSources();
  await refreshStore();
}

async function refreshStore() {
  const btn = $('btn-refresh-store');
  btn.disabled = true;
  btn.textContent = 'Refreshing...';
  try {
    await api('/api/catalog/refresh', { method: 'POST' });
    toast('Store catalog refreshed');
    await refreshAll();
  } catch (e) {
    toast(e.message, true);
  } finally {
    btn.disabled = false;
    btn.textContent = 'Refresh Store';
  }
}

async function waitForRestart(prevVersion, targetVersion) {
  const btn = $('btn-self-update');
  btn.disabled = true;
  btn.textContent = `Restarting into ${targetVersion}...`;
  if (state.eventSource) {
    try { state.eventSource.close(); } catch (_) {}
    state.eventSource = null;
  }

  let sawDisconnect = false;
  for (let i = 0; i < 60; i++) {
    await new Promise((r) => setTimeout(r, 500));
    try {
      const res = await fetch('/api/status', { cache: 'no-store' });
      if (!res.ok) {
        sawDisconnect = true;
        continue;
      }
      const s = await res.json();
      const versionChanged = prevVersion && s.version && s.version !== prevVersion;
      if (versionChanged || (sawDisconnect && !(s.self_update && s.self_update.staged))) {
        window.location.reload();
        return;
      }
    } catch (_) {
      sawDisconnect = true;
    }
  }

  toast(`Restart timed out — please restart NS2 Homebrew Manager manually to finish applying ${targetVersion}`, true);
  btn.disabled = false;
  btn.dataset.staged = '1';
  btn.classList.add('staged');
  btn.textContent = `Restart Manager (${targetVersion})`;
}

async function refreshAll() {
  await Promise.all([loadStatus(), loadCatalog(), loadLibrary()]);
}

window.addEventListener('DOMContentLoaded', async () => {
  initTabs();
  initSSE();

  $('store-sort').value = getSavedSort('ns2_store_sort', 'name_asc');
  $('library-sort').value = getSavedSort('ns2_library_sort', 'name_asc');

  $('store-search').addEventListener('input', renderStore);
  $('store-filter-status').addEventListener('change', renderStore);
  $('store-sort').addEventListener('change', (e) => {
    saveSort('ns2_store_sort', e.target.value);
    renderStore();
  });
  $('library-sort').addEventListener('change', (e) => {
    saveSort('ns2_library_sort', e.target.value);
    renderLibrary();
  });
  $('btn-refresh-store').addEventListener('click', refreshStore);
  $('btn-self-update').addEventListener('click', async () => {
    const btn = $('btn-self-update');
    const prev = btn.textContent;
    const prevVersion = state.currentVersion;
    const isStaged = btn.dataset.staged === '1';
    btn.disabled = true;
    btn.textContent = isStaged ? 'Restarting...' : 'Updating Manager...';
    try {
      if (isStaged) {
        const ver = btn.dataset.latestVersion || 'new version';
        await api('/api/restart', { method: 'POST' });
        toast(`Restarting NS2 Homebrew Manager...`);
        await waitForRestart(prevVersion, ver);
      } else {
        const res = await api('/api/self-update', { method: 'POST' });
        const ver = (res.self_update && res.self_update.latest_version) || 'new version';
        if (res.restarting) {
          toast(`Updated to ${ver} — restarting NS2 Homebrew Manager...`);
          await waitForRestart(prevVersion, ver);
        } else {
          toast(`Updated to ${ver} — click Restart Manager to apply`);
          await loadStatus();
        }
      }
    } catch (e) {
      toast(e.message, true);
      btn.disabled = false;
      btn.textContent = prev;
    }
  });

  $('btn-update-all').addEventListener('click', async () => {
    const btn = $('btn-update-all');
    btn.disabled = true;
    btn.textContent = 'Updating...';
    try {
      const res = await api('/api/update-all', { method: 'POST' });
      toast(`Updated ${(res.updated || []).length} app(s)`);
      await refreshAll();
    } catch (e) {
      toast(e.message, true);
    } finally {
      btn.disabled = false;
    }
  });

  $('upload-input').addEventListener('change', (e) => {
    if (e.target.files[0]) uploadFile(e.target.files[0]);
  });
  const dz = $('dropzone');
  dz.addEventListener('dragover', (e) => { e.preventDefault(); dz.classList.add('dragover'); });
  dz.addEventListener('dragleave', () => dz.classList.remove('dragover'));
  dz.addEventListener('drop', (e) => {
    e.preventDefault();
    dz.classList.remove('dragover');
    if (e.dataTransfer.files[0]) uploadFile(e.dataTransfer.files[0]);
  });

  $('sd-path-input').addEventListener('input', updateSdSyncButtons);
  $('btn-scan-drives').addEventListener('click', scanDrives);
  $('btn-sd-preview').addEventListener('click', () => runSdSync(true));
  $('btn-sd-sync').addEventListener('click', () => runSdSync(false));

  $('btn-scan-mtp').addEventListener('click', scanMtp);
  $('mtp-device-select').addEventListener('change', (e) => populateMtpStorages(Number(e.target.value)));
  $('mtp-storage-select').addEventListener('change', browseMtpRoot);
  $('btn-mtp-browse').addEventListener('click', browseMtpRoot);
  $('btn-mtp-preview').addEventListener('click', () => runMtpSync(true));
  $('btn-mtp-sync').addEventListener('click', () => runMtpSync(false));

  $('btn-copy-log').addEventListener('click', async () => {
    const text = $('activity-log').textContent || '';
    const btn = $('btn-copy-log');
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        document.execCommand('copy');
        document.body.removeChild(ta);
      }
      toast('Activity log copied to clipboard');
      const prev = btn.textContent;
      btn.textContent = 'Copied!';
      setTimeout(() => { btn.textContent = prev; }, 1500);
    } catch (e) {
      toast(`Failed to copy log: ${e.message}`, 'error');
    }
  });
  $('btn-clear-log').addEventListener('click', () => { $('activity-log').textContent = 'Ready.'; });
  $('btn-confirm-uninstall').addEventListener('click', async () => {
    if (!pendingUninstall) return;
    const { id, btn } = pendingUninstall;
    const chk = $('chk-delete-user-data');
    const deleteUserData = chk ? chk.checked : false;
    closeUninstallModal();
    await performUninstall(id, deleteUserData, btn);
  });
  $('btn-save-settings').addEventListener('click', saveConfig);
  $('btn-add-source').addEventListener('click', addSource);

  await loadConfig();
  await refreshAll();
  scanDrives();
});
