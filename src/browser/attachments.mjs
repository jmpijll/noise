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
  row(file, { remove, pending = false } = {}) {
    const row = document.createElement('div');
    row.className = 'attachment';
    const name = file.filename ?? file.name,
      blob = file.blob ?? (file instanceof Blob ? file : null);
    const type = file.content_type ?? file.type,
      size = file.size_bytes ?? blob?.size ?? 0;
    if (blob && images.has(type) && (file.inline || pending)) {
      const image = document.createElement('img');
      image.className = 'post-image';
      image.alt = name;
      image.src = this.url(blob);
      row.append(image);
    }
    const label = name + ' · ' + fileSize(size);
    if (!remove && blob) {
      const a = document.createElement('a');
      a.textContent = label;
      a.download = name;
      a.href = this.url(blob.slice(0, blob.size, 'application/octet-stream'));
      row.append(a);
    } else {
      const text = document.createElement('span');
      text.textContent = label + (blob ? '' : ' · File is not cached');
      row.append(text);
    }
    if (remove) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = 'Remove';
      button.setAttribute('aria-label', 'Remove ' + name);
      button.onclick = remove;
      row.append(button);
    }
    return row;
  }
}
