import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

/**
 * Compute Chromium's `--ignore-certificate-errors-spki-list` value
 * (base64-encoded SHA-256 of the leaf certificate's SubjectPublicKeyInfo DER).
 */
export function spkiHashFromPem(certPem) {
  const x509 = new crypto.X509Certificate(certPem);
  const spkiDer = x509.publicKey.export({ type: 'spki', format: 'der' });
  return crypto.createHash('sha256').update(spkiDer).digest('base64');
}

// --- Minimal ASN.1 DER helpers for pure-Node self-signed loopback X.509v3 ---

function derLen(length) {
  if (length < 0x80) return Buffer.from([length]);
  const bytes = [];
  let n = length;
  while (n > 0) {
    bytes.unshift(n & 0xff);
    n >>= 8;
  }
  return Buffer.from([0x80 | bytes.length, ...bytes]);
}

function derTag(tag, content) {
  const buf = Buffer.isBuffer(content) ? content : Buffer.concat(content);
  return Buffer.concat([Buffer.from([tag]), derLen(buf.length), buf]);
}

function derSeq(items) {
  return derTag(0x30, items);
}

function derSet(items) {
  return derTag(0x31, items);
}

function derInt(bufOrNum) {
  let buf = typeof bufOrNum === 'number'
    ? Buffer.from(bufOrNum.toString(16).padStart(2, '0').replace(/^(.(..)*)$/, '0$1'), 'hex')
    : Buffer.from(bufOrNum);
  while (buf.length > 1 && buf[0] === 0x00 && (buf[1] & 0x80) === 0) {
    buf = buf.subarray(1);
  }
  if (buf[0] & 0x80) {
    buf = Buffer.concat([Buffer.from([0x00]), buf]);
  }
  return derTag(0x02, buf);
}

function derOid(oidStr) {
  const parts = oidStr.split('.').map(Number);
  const out = [parts[0] * 40 + parts[1]];
  for (let i = 2; i < parts.length; i++) {
    let val = parts[i];
    const enc = [val & 0x7f];
    val >>= 7;
    while (val > 0) {
      enc.unshift((val & 0x7f) | 0x80);
      val >>= 7;
    }
    out.push(...enc);
  }
  return derTag(0x06, Buffer.from(out));
}

function derBitString(buf) {
  return derTag(0x03, Buffer.concat([Buffer.from([0x00]), buf]));
}

function derOctetString(buf) {
  return derTag(0x04, buf);
}

function derUtf8(str) {
  return derTag(0x0c, Buffer.from(str, 'utf8'));
}

function derUtcTime(date) {
  const yy = String(date.getUTCFullYear() % 100).padStart(2, '0');
  const mm = String(date.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(date.getUTCDate()).padStart(2, '0');
  const hh = String(date.getUTCHours()).padStart(2, '0');
  const mi = String(date.getUTCMinutes()).padStart(2, '0');
  const ss = String(date.getUTCSeconds()).padStart(2, '0');
  return derTag(0x17, Buffer.from(`${yy}${mm}${dd}${hh}${mi}${ss}Z`, 'ascii'));
}

function derContext(tagNum, content, constructed = true) {
  const tag = (constructed ? 0xa0 : 0x80) | tagNum;
  return derTag(tag, content);
}

function derPem(label, der) {
  const b64 = der.toString('base64');
  const lines = b64.match(/.{1,64}/g) || [];
  return `-----BEGIN ${label}-----\n${lines.join('\n')}\n-----END ${label}-----\n`;
}

/**
 * Pure-Node ephemeral self-signed ECDSA P-256 certificate covering 127.0.0.1 and localhost.
 * Used as a fallback when `noise-server web-cert` is not available (e.g. standalone --self-test).
 */
export function generateNodeSelfSignedCert(certDir, host = '127.0.0.1') {
  fs.mkdirSync(certDir, { recursive: true });
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ec', {
    namedCurve: 'P-256',
  });
  const spkiDer = publicKey.export({ type: 'spki', format: 'der' });
  const keyPem = privateKey.export({ type: 'pkcs8', format: 'pem' });

  // ecdsa-with-SHA256: 1.2.840.10045.4.3.2
  const sigAlg = derSeq([derOid('1.2.840.10045.4.3.2')]);
  const serial = crypto.randomBytes(16);
  serial[0] &= 0x7f;
  if (serial[0] === 0) serial[0] = 1;

  // Subject / Issuer: CN=<host>
  const name = derSeq([
    derSet([derSeq([derOid('2.5.4.3'), derUtf8(host)])]),
  ]);

  const now = Date.now();
  const notBefore = new Date(now - 60 * 60 * 1000);
  const notAfter = new Date(now + 7 * 24 * 60 * 60 * 1000);
  const validity = derSeq([derUtcTime(notBefore), derUtcTime(notAfter)]);

  // SubjectAltName (2.5.29.17): dNSName localhost + iPAddress 127.0.0.1 (+ host if distinct)
  const sanEntries = [
    derContext(2, Buffer.from('localhost', 'ascii'), false),
    derContext(7, Buffer.from([127, 0, 0, 1]), false),
  ];
  if (host !== 'localhost' && host !== '127.0.0.1') {
    const ipv4 = host.match(/^(\d+)\.(\d+)\.(\d+)\.(\d+)$/);
    if (ipv4) {
      sanEntries.push(derContext(7, Buffer.from(ipv4.slice(1).map(Number)), false));
    } else {
      sanEntries.push(derContext(2, Buffer.from(host, 'ascii'), false));
    }
  }
  const sanExt = derSeq([
    derOid('2.5.29.17'),
    derOctetString(derSeq(sanEntries)),
  ]);

  // BasicConstraints (2.5.29.19): CA=FALSE
  const bcExt = derSeq([
    derOid('2.5.29.19'),
    derTag(0x01, Buffer.from([0xff])), // critical: TRUE
    derOctetString(derSeq([])),
  ]);

  // KeyUsage (2.5.29.15): digitalSignature (bit 0 = 0x80)
  const kuExt = derSeq([
    derOid('2.5.29.15'),
    derTag(0x01, Buffer.from([0xff])),
    derOctetString(derTag(0x03, Buffer.from([0x07, 0x80]))),
  ]);

  // ExtendedKeyUsage (2.5.29.37): serverAuth (1.3.6.1.5.5.7.3.1)
  const ekuExt = derSeq([
    derOid('2.5.29.37'),
    derOctetString(derSeq([derOid('1.3.6.1.5.5.7.3.1')])),
  ]);

  const extensions = derContext(3, derSeq([bcExt, kuExt, ekuExt, sanExt]), true);

  const tbs = derSeq([
    derContext(0, derInt(2), true), // version v3 (2)
    derInt(serial),
    sigAlg,
    name,
    validity,
    name,
    spkiDer,
    extensions,
  ]);

  const signature = crypto.sign('sha256', tbs, privateKey);
  const certDer = derSeq([tbs, sigAlg, derBitString(signature)]);
  const certPem = derPem('CERTIFICATE', certDer);

  const certPath = path.join(certDir, 'cert.pem');
  const keyPath = path.join(certDir, 'key.pem');
  fs.writeFileSync(certPath, certPem, { mode: 0o600 });
  fs.writeFileSync(keyPath, keyPem, { mode: 0o600 });

  return {
    certPath,
    keyPath,
    certPem,
    keyPem,
    spkiBase64: spkiHashFromPem(certPem),
    generator: 'node-ecdsa-p256',
  };
}

/**
 * Generate a self-signed loopback TLS certificate using `noise-server web-cert`
 * when available, falling back to pure-Node ECDSA P-256 generation otherwise.
 */
export function generateLoopbackCert({ dir, host = '127.0.0.1', noiseServerBin = null }) {
  if (noiseServerBin && fs.existsSync(noiseServerBin)) {
    execFileSync(noiseServerBin, ['web-cert', dir, host], {
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    });
    const certPath = path.join(dir, 'cert.pem');
    const keyPath = path.join(dir, 'key.pem');
    const certPem = fs.readFileSync(certPath, 'utf8');
    const keyPem = fs.readFileSync(keyPath, 'utf8');
    return {
      certPath,
      keyPath,
      certPem,
      keyPem,
      spkiBase64: spkiHashFromPem(certPem),
      generator: 'noise-server web-cert',
    };
  }
  return generateNodeSelfSignedCert(dir, host);
}
