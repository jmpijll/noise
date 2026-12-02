const images = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/avif', 'image/gif']);
export function fileSize(bytes) {
  return bytes >= 1048576
    ? (bytes / 1048576).toLocaleString(undefined, { maximumFractionDigits: 1 }) + ' MiB'
    : bytes >= 1024
      ? (bytes / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 }) + ' KiB'
      : bytes + ' B';
}
// Keep object URLs alive only as long as their rendered list (history or draft).
export class AttachmentList {
  urls = [];
  clear() {
    for (const url of this.urls) URL.revokeObjectURL(url);
    this.urls.length = 0;
  }
  url(blob) {
    const result = URL.createObjectURL(blob);
    this.urls.push(result);
    return result;
  }
  row(file, { remove, pending = false, onPreview = null } = {}) {
    const row = document.createElement('div');
    row.className = 'attachment';
    const name = file.filename ?? file.name,
      blob = file.blob ?? (file instanceof Blob ? file : null);
    const type = file.content_type ?? file.type,
      size = file.size_bytes ?? blob?.size ?? 0;
    const isImage = !!(blob && images.has(type) && (file.inline || pending));
    const downloadUrl = !remove && blob ? this.url(blob.slice(0, blob.size, 'application/octet-stream')) : null;
    if (isImage) {
      row.classList.add('attachment-image-card');
      const image = document.createElement('img');
      image.className = 'post-image';
      image.alt = name;
      const previewUrl = this.url(blob);
      image.src = previewUrl;
      if (onPreview) {
        image.classList.add('is-zoomable');
        image.tabIndex = 0;
        image.setAttribute('role', 'button');
        image.setAttribute('aria-label', 'View ' + name + ' full size');
        const open = () => onPreview({ src: previewUrl, title: name, downloadUrl: downloadUrl || previewUrl, downloadName: name });
        image.onclick = open;
        image.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); open(); } };
      }
      row.append(image);
    }
    const meta = document.createElement('div');
    meta.className = 'attachment-meta';
    const sizeText = fileSize(size);
    if (downloadUrl) {
      const a = document.createElement('a');
      a.textContent = name;
      a.download = name;
      a.href = downloadUrl;
      const sizeSpan = document.createElement('span');
      sizeSpan.className = 'attachment-size tabular';
      sizeSpan.textContent = sizeText;
      meta.append(a, sizeSpan);
    } else {
      const text = document.createElement('span');
      text.textContent = name + (blob ? '' : ' · File is not cached');
      const sizeSpan = document.createElement('span');
      sizeSpan.className = 'attachment-size tabular';
      sizeSpan.textContent = sizeText;
      meta.append(text, sizeSpan);
    }
    if (remove) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = 'Remove';
      button.setAttribute('aria-label', 'Remove ' + name);
      button.onclick = remove;
      meta.append(button);
    }
    row.append(meta);
    return row;
  }
}
