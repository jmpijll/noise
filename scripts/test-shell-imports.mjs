// Check the shipped client's literal dependencies against the same asset table
// as the offline shells. The browser-only sw.js publishes the manifest itself.
import assert from 'node:assert/strict';
import test from 'node:test';
import { assetMap, shellBuild } from './dev-ui.mjs';

test('the offline build contains the page scripts, imports, workers, worklets and wasm', async () => {
  const table = assetMap();
  const { files, bodies, version } = await shellBuild(table, { salt: '' });
  const origin = 'https://noise.invalid';
  const url = path => origin + (path === '/client/' ? '' : table.prefix + version) + path;
  const listed = new Set(files.map(url));
  for (const path of files) {
    if (path !== '/client/' && !/\.m?js$/.test(path)) continue;
    const source = bodies.get(path).toString();
    const check = specifier => {
      assert.ok(listed.has(new URL(specifier, url(path)).href), path + ' loads ' + specifier);
    };
    for (const [, src] of source.matchAll(/<script\b[^>]*\bsrc=["']([^"']+)["']/gi)) check(src);
    for (const [, spec] of source.matchAll(/^\s*(?:import|export)\s+(?:[^;'"]*?\bfrom\s*)?["']([^"']+)["']/gm)) check(spec);
    for (const [, spec] of source.matchAll(/\b(?:import|importScripts|(?:Shared)?Worker|addModule)\s*\(\s*["'`]([^"'`]+)["'`]/g)) check(spec);
    // Include URL constants selected before addModule() or fetch(), such as
    // both voice filters. The bundled media worker uses an inline Blob.
    for (const [, asset] of source.matchAll(/["'`]([^"'\s`]+\.(?:m?js|wasm|bin)(?:[?#][^"'\s`]*)?)["'`]/g)) {
      if (path !== '/client/pwa.mjs' || asset !== 'sw.js') check(asset);
    }
  }
});
