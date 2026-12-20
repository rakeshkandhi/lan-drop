(() => {
  const state = {
    queue: [],
    uploaded: [],
    filter: 'all',
    view: 'grid',
    uploading: false,
    modalIndex: -1,
    nextId: 1,
    serverUrl: location.origin,
    tailscaleUrl: null,
    interfaces: [],
    qrIndex: 0,
  };

  const $ = (id) => document.getElementById(id);

  const dropzone = $('dropzone');
  const imageInput = $('imageInput');
  const anyInput = $('anyInput');
  const queueSection = $('queueSection');
  const queueGrid = $('queueGrid');
  const queueSummary = $('queueSummary');
  const uploadBtn = $('uploadBtn');
  const clearQueueBtn = $('clearQueueBtn');
  const overallProgress = $('overallProgress');
  const overallBar = $('overallBar');
  const uploadedContainer = $('uploadedContainer');
  const uploadedSummary = $('uploadedSummary');
  const viewToggleBtn = $('viewToggleBtn');
  const serverUrlEl = $('serverUrl');
  const folderInfoEl = $('folderInfo');
  const toastEl = $('toast');

  const previewModal = $('previewModal');
  const modalName = $('modalName');
  const modalMeta = $('modalMeta');
  const modalContent = $('modalContent');
  const modalDownloadBtn = $('modalDownloadBtn');
  const modalPrevBtn = $('modalPrevBtn');
  const modalNextBtn = $('modalNextBtn');

  const qrModal = $('qrModal');
  const qrImg = $('qrImg');
  const qrHint = $('qrHint');
  const qrUrlText = $('qrUrlText');
  const qrIfaces = $('qrIfaces');
  const showTailscaleQrBtn = $('showTailscaleQrBtn');

  let toastTimer = null;
  function toast(msg) {
    toastEl.textContent = msg;
    toastEl.classList.add('show');
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => toastEl.classList.remove('show'), 2600);
  }

  function formatBytes(bytes) {
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    let val = bytes || 0;
    let idx = 0;
    while (val >= 1024 && idx < units.length - 1) { val /= 1024; idx++; }
    return idx === 0 ? `${val} B` : `${val.toFixed(1)} ${units[idx]}`;
  }

  function formatTime(unixSec) {
    if (!unixSec) return '';
    const d = new Date(unixSec * 1000);
    return d.toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  }

  function fileExt(name) {
    const dot = name.lastIndexOf('.');
    return dot > 0 && dot < name.length - 1 ? name.slice(dot + 1, dot + 6) : 'FILE';
  }

  function escapeHtml(str) {
    return str.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }

  function fileUrl(name, download = false) {
    return `/files/${encodeURIComponent(name)}${download ? '?download=1' : ''}`;
  }

  function filteredUploaded() {
    if (state.filter === 'images') return state.uploaded.filter((f) => f.is_image);
    if (state.filter === 'other') return state.uploaded.filter((f) => !f.is_image);
    return state.uploaded;
  }

  function addFiles(fileList) {
    const incoming = Array.from(fileList || []);
    if (!incoming.length) return;
    for (const file of incoming) {
      const isImage = file.type.startsWith('image/') || /\.(jpe?g|png|gif|webp|bmp|svg|avif)$/i.test(file.name);
      state.queue.push({
        id: state.nextId++,
        file,
        isImage,
        previewUrl: isImage ? URL.createObjectURL(file) : null,
        progress: 0,
        status: 'ready',
        error: null,
        savedName: null,
      });
    }
    renderQueue();
  }

  function removeQueueItem(id) {
    const idx = state.queue.findIndex((item) => item.id === id);
    if (idx === -1) return;
    if (state.queue[idx].previewUrl) URL.revokeObjectURL(state.queue[idx].previewUrl);
    state.queue.splice(idx, 1);
    renderQueue();
  }

  function clearQueue(onlyDone = false) {
    const keep = [];
    for (const item of state.queue) {
      if (onlyDone && item.status !== 'done') {
        keep.push(item);
      } else if (item.previewUrl) {
        URL.revokeObjectURL(item.previewUrl);
      }
    }
    state.queue = keep;
    renderQueue();
  }

  function renderQueue() {
    if (!state.queue.length) {
      queueSection.classList.add('hidden');
      queueGrid.innerHTML = '';
      overallProgress.classList.remove('show');
      overallBar.style.width = '0%';
      return;
    }
    queueSection.classList.remove('hidden');
    const totalBytes = state.queue.reduce((acc, q) => acc + q.file.size, 0);
    const pendingCount = state.queue.filter((q) => q.status === 'ready' || q.status === 'error').length;
    queueSummary.textContent = `${state.queue.length} file${state.queue.length === 1 ? '' : 's'} · ${formatBytes(totalBytes)}`;
    uploadBtn.disabled = state.uploading || pendingCount === 0;
    uploadBtn.textContent = state.uploading ? 'Uploading...' : (pendingCount === state.queue.length ? 'Upload All' : `Upload (${pendingCount})`);
    clearQueueBtn.disabled = state.uploading;

    queueGrid.innerHTML = state.queue.map((item) => {
      const thumb = item.previewUrl
        ? `<img src="${item.previewUrl}" alt="${escapeHtml(item.file.name)}">`
        : `<span class="ext-badge">${escapeHtml(fileExt(item.file.name))}</span>`;
      const chip = item.status === 'uploading'
        ? `<span class="status-chip uploading">${item.progress}%</span>`
        : item.status === 'done'
          ? `<span class="status-chip done">Uploaded</span>`
          : item.status === 'error'
            ? `<span class="status-chip error">Failed</span>`
            : '';
      const removeBtn = state.uploading
        ? ''
        : `<button class="remove-btn" type="button" data-remove="${item.id}" title="Remove">&times;</button>`;
      const barColor = item.status === 'done' ? 'var(--green)' : item.status === 'error' ? 'var(--red)' : 'var(--accent)';
      return `
        <div class="file-card" data-qid="${item.id}">
          <div class="thumb">${thumb}${removeBtn}${chip}</div>
          <div class="card-progress"><div style="width:${item.progress}%;background:${barColor}"></div></div>
          <div class="card-meta">
            <div class="card-name" title="${escapeHtml(item.file.name)}">${escapeHtml(item.file.name)}</div>
            <div class="card-sub">
              <span>${formatBytes(item.file.size)}</span>
              <span>${item.status === 'done' ? 'Saved' : item.status === 'error' ? 'Retry' : item.status === 'uploading' ? 'Sending' : 'Ready'}</span>
            </div>
          </div>
        </div>
      `;
    }).join('');
  }

  function uploadOne(item, onProgress) {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open('POST', '/upload?name=' + encodeURIComponent(item.file.name));
      xhr.upload.addEventListener('progress', (e) => {
        if (e.lengthComputable) {
          item.progress = Math.round((e.loaded / e.total) * 100);
          onProgress(e.loaded);
          updateQueueCard(item);
        }
      });
      xhr.addEventListener('load', () => {
        if (xhr.status >= 200 && xhr.status < 300) {
          try {
            const data = JSON.parse(xhr.responseText);
            resolve(data);
          } catch {
            resolve({ ok: true, name: item.file.name });
          }
        } else {
          reject(new Error(`HTTP ${xhr.status}`));
        }
      });
      xhr.addEventListener('error', () => reject(new Error('Network error')));
      xhr.addEventListener('abort', () => reject(new Error('Cancelled')));
      xhr.send(item.file);
    });
  }

  function updateQueueCard(item) {
    const card = queueGrid.querySelector(`[data-qid="${item.id}"]`);
    if (!card) return;
    const bar = card.querySelector('.card-progress > div');
    if (bar) bar.style.width = `${item.progress}%`;
    const chip = card.querySelector('.status-chip');
    if (chip && item.status === 'uploading') chip.textContent = `${item.progress}%`;
  }

  async function uploadAll() {
    const targets = state.queue.filter((q) => q.status === 'ready' || q.status === 'error');
    if (!targets.length || state.uploading) return;

    state.uploading = true;
    overallProgress.classList.add('show');
    const totalBytes = targets.reduce((acc, q) => acc + q.file.size, 0) || 1;
    let finishedBytes = 0;
    let okCount = 0;
    let failCount = 0;

    renderQueue();

    for (const item of targets) {
      item.status = 'uploading';
      item.progress = 0;
      item.error = null;
      renderQueue();
      try {
        const res = await uploadOne(item, (loaded) => {
          const pct = Math.min(100, Math.round(((finishedBytes + loaded) / totalBytes) * 100));
          overallBar.style.width = `${pct}%`;
        });
        item.status = 'done';
        item.progress = 100;
        item.savedName = res.name || item.file.name;
        okCount++;
        finishedBytes += item.file.size;
        overallBar.style.width = `${Math.min(100, Math.round((finishedBytes / totalBytes) * 100))}%`;
        await loadUploaded();
      } catch (err) {
        item.status = 'error';
        item.error = err.message;
        failCount++;
      }
      renderQueue();
    }

    state.uploading = false;
    renderQueue();
    if (failCount === 0) {
      toast(`Uploaded ${okCount} file${okCount === 1 ? '' : 's'}!`);
      setTimeout(() => {
        if (!state.uploading) clearQueue(true);
      }, 900);
    } else {
      toast(`Uploaded ${okCount}, failed ${failCount}`);
    }
  }

  function renderUploaded() {
    const totalBytes = state.uploaded.reduce((acc, f) => acc + f.size, 0);
    uploadedSummary.textContent = `${state.uploaded.length} file${state.uploaded.length === 1 ? '' : 's'} · ${formatBytes(totalBytes)}`;

    const items = filteredUploaded();
    if (!items.length) {
      uploadedContainer.innerHTML = `<div class="empty">${state.uploaded.length ? 'No files match this filter.' : 'No uploaded files yet. Pick some photos above to get started.'}</div>`;
      return;
    }

    if (state.view === 'list') {
      uploadedContainer.innerHTML = `<div class="list-view">${items.map((f, idx) => `
        <div class="list-row" data-open="${idx}">
          <div class="list-thumb">${f.is_image ? `<img src="${fileUrl(f.name)}" loading="lazy" alt="${escapeHtml(f.name)}">` : escapeHtml(fileExt(f.name))}</div>
          <div style="min-width:0">
            <div class="card-name" title="${escapeHtml(f.name)}">${escapeHtml(f.name)}</div>
            <div class="card-sub"><span>${formatBytes(f.size)}</span><span>${formatTime(f.modified)}</span></div>
          </div>
          <span class="badge">${f.is_image ? 'Image' : f.is_video ? 'Video' : escapeHtml(fileExt(f.name))}</span>
        </div>
      `).join('')}</div>`;
      return;
    }

    uploadedContainer.innerHTML = `<div class="grid">${items.map((f, idx) => `
      <div class="file-card clickable" data-open="${idx}">
        <div class="thumb">
          ${f.is_image
            ? `<img src="${fileUrl(f.name)}" loading="lazy" alt="${escapeHtml(f.name)}">`
            : `<span class="ext-badge">${escapeHtml(fileExt(f.name))}</span>`}
        </div>
        <div class="card-meta">
          <div class="card-name" title="${escapeHtml(f.name)}">${escapeHtml(f.name)}</div>
          <div class="card-sub"><span>${formatBytes(f.size)}</span><span>${formatTime(f.modified)}</span></div>
        </div>
      </div>
    `).join('')}</div>`;
  }

  async function loadUploaded() {
    try {
      const res = await fetch('/api/files', { cache: 'no-store' });
      if (!res.ok) throw new Error('Failed to load files');
      state.uploaded = await res.json();
      renderUploaded();
    } catch {
      toast('Could not refresh uploaded files');
    }
  }

  async function loadInfo() {
    try {
      const res = await fetch('/api/info', { cache: 'no-store' });
      if (!res.ok) return;
      const info = await res.json();
      state.interfaces = Array.isArray(info.interfaces) ? info.interfaces : [];
      state.serverUrl = info.primary_url || location.origin;
      state.tailscaleUrl = info.tailscale_url || null;
      serverUrlEl.textContent = state.serverUrl;
      folderInfoEl.textContent = `Saving to folder: ${info.folder}`;
      showTailscaleQrBtn.classList.toggle('hidden', !state.tailscaleUrl);
    } catch {
      serverUrlEl.textContent = location.origin;
    }
  }

  function renderQrModal(target = 0) {
    const isTailscale = target === 'tailscale' && Boolean(state.tailscaleUrl);
    state.qrIndex = isTailscale ? 'tailscale' : (typeof target === 'number' ? target : 0);
    if (isTailscale) {
      qrUrlText.textContent = state.tailscaleUrl;
      qrHint.textContent = 'Public Tailscale Funnel URL — works from any device on the internet.';
      qrImg.src = `/api/qr?tailscale=1&t=${Date.now()}`;
    } else {
      const iface = state.interfaces[state.qrIndex];
      const url = iface ? iface.url : state.serverUrl;
      qrUrlText.textContent = url;
      qrHint.textContent = 'Make sure both devices are on the same Wi-Fi.';
      qrImg.src = `/api/qr?i=${state.qrIndex}&t=${Date.now()}`;
    }
    const showTabs = state.interfaces.length > 1 || Boolean(state.tailscaleUrl);
    if (showTabs) {
      const tabs = state.interfaces.map((n, i) => `
        <button type="button" class="btn-sm ${!isTailscale && i === state.qrIndex ? 'btn-primary' : 'btn-ghost'}" data-qri="${i}">${escapeHtml(n.interface)}</button>
      `);
      if (state.tailscaleUrl) {
        tabs.push(`<button type="button" class="btn-sm ${isTailscale ? 'btn-primary' : 'btn-ghost'}" data-qri="tailscale">Tailscale</button>`);
      }
      qrIfaces.classList.remove('hidden');
      qrIfaces.innerHTML = tabs.join('');
    } else {
      qrIfaces.classList.add('hidden');
    }
  }

  function openQrModal(target = 0) {
    renderQrModal(target);
    qrModal.classList.remove('hidden');
  }

  function closeQrModal() {
    qrModal.classList.add('hidden');
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const ta = document.createElement('textarea');
      ta.value = text;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      ta.remove();
    }
    toast('URL copied!');
  }

  function openModal(idx) {
    const items = filteredUploaded();
    if (!items.length || idx < 0 || idx >= items.length) return;
    state.modalIndex = idx;
    const f = items[idx];
    modalName.textContent = f.name;
    modalMeta.textContent = `${formatBytes(f.size)} · ${formatTime(f.modified)} (${idx + 1}/${items.length})`;
    modalDownloadBtn.href = fileUrl(f.name, true);
    modalDownloadBtn.setAttribute('download', f.name);
    modalPrevBtn.classList.toggle('hidden', items.length <= 1);
    modalNextBtn.classList.toggle('hidden', items.length <= 1);

    if (f.is_image) {
      modalContent.innerHTML = `<img src="${fileUrl(f.name)}" alt="${escapeHtml(f.name)}">`;
    } else if (f.is_video) {
      modalContent.innerHTML = `<video src="${fileUrl(f.name)}" controls playsinline></video>`;
    } else {
      modalContent.innerHTML = `<div class="modal-fallback"><div class="ext-badge" style="margin-bottom:14px">${escapeHtml(fileExt(f.name))}</div><div>${escapeHtml(f.name)}</div><p style="color:var(--muted);font-size:0.85rem">No inline preview for this file type.</p></div>`;
    }
    previewModal.classList.remove('hidden');
  }

  function closeModal() {
    previewModal.classList.add('hidden');
    modalContent.innerHTML = '';
    state.modalIndex = -1;
  }

  function stepModal(delta) {
    const items = filteredUploaded();
    if (!items.length || state.modalIndex === -1) return;
    openModal((state.modalIndex + delta + items.length) % items.length);
  }

  async function deleteCurrentFile() {
    const items = filteredUploaded();
    const f = items[state.modalIndex];
    if (!f) return;
    if (!confirm(`Delete "${f.name}" from your Mac?`)) return;
    try {
      const res = await fetch('/api/files/' + encodeURIComponent(f.name), { method: 'DELETE' });
      if (!res.ok) throw new Error('Delete failed');
      toast(`Deleted ${f.name}`);
      await loadUploaded();
      const remaining = filteredUploaded();
      if (!remaining.length) closeModal();
      else openModal(Math.min(state.modalIndex, remaining.length - 1));
    } catch {
      toast('Could not delete file');
    }
  }

  $('pickImagesBtn').addEventListener('click', () => imageInput.click());
  $('pickAnyBtn').addEventListener('click', () => anyInput.click());
  imageInput.addEventListener('change', (e) => { addFiles(e.target.files); e.target.value = ''; });
  anyInput.addEventListener('change', (e) => { addFiles(e.target.files); e.target.value = ''; });

  ['dragenter', 'dragover'].forEach((evt) => {
    dropzone.addEventListener(evt, (e) => { e.preventDefault(); dropzone.classList.add('drag'); });
  });
  ['dragleave', 'drop'].forEach((evt) => {
    dropzone.addEventListener(evt, (e) => { e.preventDefault(); dropzone.classList.remove('drag'); });
  });
  dropzone.addEventListener('drop', (e) => addFiles(e.dataTransfer.files));

  queueGrid.addEventListener('click', (e) => {
    const btn = e.target.closest('[data-remove]');
    if (btn) removeQueueItem(Number(btn.dataset.remove));
  });

  uploadBtn.addEventListener('click', uploadAll);
  clearQueueBtn.addEventListener('click', () => clearQueue(false));
  $('refreshBtn').addEventListener('click', loadUploaded);

  viewToggleBtn.addEventListener('click', () => {
    state.view = state.view === 'grid' ? 'list' : 'grid';
    viewToggleBtn.textContent = state.view === 'grid' ? 'List' : 'Grid';
    renderUploaded();
  });

  document.querySelectorAll('.filter-bar button').forEach((btn) => {
    btn.addEventListener('click', () => {
      document.querySelectorAll('.filter-bar button').forEach((b) => b.classList.remove('active'));
      btn.classList.add('active');
      state.filter = btn.dataset.filter;
      renderUploaded();
    });
  });

  uploadedContainer.addEventListener('click', (e) => {
    const el = e.target.closest('[data-open]');
    if (el) openModal(Number(el.dataset.open));
  });

  $('modalCloseBtn').addEventListener('click', closeModal);
  modalPrevBtn.addEventListener('click', () => stepModal(-1));
  modalNextBtn.addEventListener('click', () => stepModal(1));
  $('modalDeleteBtn').addEventListener('click', deleteCurrentFile);
  previewModal.addEventListener('click', (e) => {
    if (e.target === previewModal) closeModal();
  });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && !qrModal.classList.contains('hidden')) {
      closeQrModal();
      return;
    }
    if (previewModal.classList.contains('hidden')) return;
    if (e.key === 'Escape') closeModal();
    if (e.key === 'ArrowLeft') stepModal(-1);
    if (e.key === 'ArrowRight') stepModal(1);
  });

  $('showQrBtn').addEventListener('click', () => openQrModal(0));
  showTailscaleQrBtn.addEventListener('click', () => openQrModal('tailscale'));
  $('qrCloseBtn').addEventListener('click', closeQrModal);
  qrModal.addEventListener('click', (e) => {
    if (e.target === qrModal) closeQrModal();
  });
  qrIfaces.addEventListener('click', (e) => {
    const btn = e.target.closest('[data-qri]');
    if (!btn) return;
    const val = btn.dataset.qri;
    renderQrModal(val === 'tailscale' ? 'tailscale' : Number(val));
  });
  $('qrCopyBtn').addEventListener('click', () => {
    if (state.qrIndex === 'tailscale' && state.tailscaleUrl) {
      copyText(state.tailscaleUrl);
    } else {
      const iface = state.interfaces[state.qrIndex];
      copyText(iface ? iface.url : state.serverUrl);
    }
  });

  $('copyUrlBtn').addEventListener('click', () => copyText(state.serverUrl));

  loadInfo();
  loadUploaded();
})();
