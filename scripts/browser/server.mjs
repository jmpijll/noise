import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const FIXTURE_PATH = path.join(__dirname, 'fixture.html');

function readRequestBody(req, limitBytes = 256 * 1024) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let total = 0;
    req.on('data', (chunk) => {
      total += chunk.length;
      if (total > limitBytes) {
        reject(new Error('Request body too large'));
        req.destroy();
        return;
      }
      chunks.push(chunk);
    });
    req.on('end', () => resolve(Buffer.concat(chunks)));
    req.on('error', reject);
  });
}

export function upstreamRequest({
  baseUrl,
  method = 'POST',
  reqPath = '/api/v1/request',
  headers = {},
  body = null,
  ca = null,
  rejectUnauthorized = true,
  timeoutMs = 15000,
}) {
  const target = new URL(reqPath, baseUrl);
  const isHttps = target.protocol === 'https:';
  const mod = isHttps ? https : http;
  const payload = body === null ? null : Buffer.isBuffer(body) ? body : Buffer.from(body, 'utf8');
  const reqHeaders = { ...headers };
  if (payload !== null && !reqHeaders['content-length']) {
    reqHeaders['content-length'] = String(payload.length);
  }

  return new Promise((resolve, reject) => {
    const options = {
      protocol: target.protocol,
      hostname: target.hostname,
      port: target.port || (isHttps ? 443 : 80),
      path: target.pathname + target.search,
      method,
      headers: reqHeaders,
      timeout: timeoutMs,
    };
    if (isHttps) {
      if (ca) options.ca = ca;
      options.rejectUnauthorized = rejectUnauthorized;
    }

    const req = mod.request(options, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => {
        resolve({
          status: res.statusCode || 0,
          headers: res.headers,
          body: Buffer.concat(chunks),
        });
      });
    });

    req.on('timeout', () => {
      req.destroy(new Error(`Upstream timeout after ${timeoutMs}ms (${method} ${target.pathname})`));
    });
    req.on('error', reject);

    if (payload !== null) {
      req.write(payload);
    }
    req.end();
  });
}

export async function startHarnessServer({
  certPem,
  keyPem,
  listenHost = '127.0.0.1',
  listenPort = 0,
  upstreamUrl = null,
  upstreamCertPem = null,
  preserveOrigin = true,
} = {}) {
  const fixtureHtml = fs.readFileSync(FIXTURE_PATH, 'utf8');
  const state = {
    upstreamUrl,
    upstreamCertPem,
    preserveOrigin,
  };

  const server = https.createServer({ cert: certPem, key: keyPem }, async (req, res) => {
    try {
      const urlPath = (req.url || '/').split('?')[0];

      if (req.method === 'GET' && (urlPath === '/' || urlPath === '/fixture.html')) {
        res.writeHead(200, {
          'Content-Type': 'text/html; charset=utf-8',
          'Cache-Control': 'no-store',
        });
        res.end(fixtureHtml);
        return;
      }

      if (urlPath === '/health' && (req.method === 'GET' || req.method === 'HEAD')) {
        if (!state.upstreamUrl) {
          res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
          res.end(JSON.stringify({ ok: true, mode: 'self-test' }));
          return;
        }
        const up = await upstreamRequest({
          baseUrl: state.upstreamUrl,
          method: req.method,
          reqPath: '/health',
          ca: state.upstreamCertPem,
          rejectUnauthorized: true,
        });
        res.writeHead(up.status, {
          'Content-Type': up.headers['content-type'] || 'application/json',
          'Cache-Control': 'no-store',
        });
        res.end(up.body);
        return;
      }

      if (urlPath === '/api/v1/request' && req.method === 'POST') {
        if (!state.upstreamUrl) {
          res.writeHead(503, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ ok: false, error: 'no_upstream_configured' }));
          return;
        }
        const body = await readRequestBody(req);
        const forwardHeaders = {
          'content-type': req.headers['content-type'] || 'application/json',
        };
        if (state.preserveOrigin) {
          if (req.headers.origin) forwardHeaders.origin = req.headers.origin;
          if (req.headers['sec-fetch-site']) {
            forwardHeaders['sec-fetch-site'] = req.headers['sec-fetch-site'];
          }
        }
        const up = await upstreamRequest({
          baseUrl: state.upstreamUrl,
          method: 'POST',
          reqPath: '/api/v1/request',
          headers: forwardHeaders,
          body,
          ca: state.upstreamCertPem,
          rejectUnauthorized: true,
        });
        res.writeHead(up.status, {
          'Content-Type': up.headers['content-type'] || 'application/json',
          'Cache-Control': 'no-store',
        });
        res.end(up.body);
        return;
      }

      res.writeHead(404, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: 'not_found' }));
    } catch (err) {
      res.writeHead(502, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: `proxy_error: ${err.message}` }));
    }
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(listenPort, listenHost, () => {
      server.off('error', reject);
      resolve();
    });
  });

  const addr = server.address();
  const origin = `https://${listenHost}:${addr.port}`;

  return {
    origin,
    port: addr.port,
    setUpstream({ upstreamUrl: u, upstreamCertPem: c, preserveOrigin: p }) {
      state.upstreamUrl = u;
      state.upstreamCertPem = c;
      if (typeof p === 'boolean') state.preserveOrigin = p;
    },
    async close() {
      if (typeof server.closeAllConnections === 'function') {
        server.closeAllConnections();
      }
      await new Promise((resolve) => server.close(() => resolve()));
    },
  };
}
