import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

// Treat the PR body as data only. Do not fetch evidence links or echo contributor input.
export function review(pr, files) {
  const errors = [];
  if (!files.length || files.length !== pr.changed_files) {
    return ['File list incomplete. Refresh the PR or split an oversized change.'];
  }
  const paths = files.flatMap(file => [file.filename, file.previous_filename].filter(Boolean));
  const body = (pr.body || '').replace(/<!--[\s\S]*?-->/g, '');
  const field = name => body.match(new RegExp('^' + name + ':([^\\r\\n]*)', 'im'))?.[1].trim() || '';
  const required = name => {
    if (!field(name) || /^(?:todo|tbd|n\/?a|-|\.+)$/i.test(field(name))) errors.push('Complete the ' + name + ' field.');
  };
  for (const name of ['Journey', 'Verification', 'Risk']) required(name);
  const impact = field('UI impact').toLowerCase();
  if (!['unchanged', 'existing', 'new'].includes(impact)) errors.push('Choose one UI impact value from CONTRIBUTING.md.');
  const interfacePath = /^(?:src\/(?:browser|desktop)\/|desktop\/|assets\/|docs\/design-system\/)/;
  if (paths.some(path => interfacePath.test(path)) || impact !== 'unchanged') required('Design rationale');
  if (impact === 'unchanged') return errors;

  const link = name => {
    const url = field(name).match(/https:\/\/[^\s)<>]+/i)?.[0];
    if (!URL.canParse(url)) errors.push('Provide a public HTTPS link for ' + name + '.');
    return url;
  };
  if (link('Before') === link('After')) errors.push('Show separate before and after frames.');
  required('Design checks');
  if (impact === 'new') {
    link('Decision');
    const changed = files.filter(f => f.status !== 'removed').map(f => f.filename);
    for (const path of ['docs/design-system/decisions.md', 'docs/design-system/index.html']) {
      if (!changed.includes(path)) errors.push('Update ' + path + ' for the new pattern.');
    }
    if (!changed.some(path => /^scripts\/(?:test-[^/]+|browser\/[^/]+)\.mjs$/.test(path) || /^tests\/.+\.rs$/.test(path))) {
      errors.push('Add regression coverage for the new pattern.');
    }
  }
  return errors;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const read = path => JSON.parse(readFileSync(path, 'utf8'));
  const errors = review(read(process.argv[2]).pull_request, read(process.argv[3]).flat());
  for (const error of errors) console.error('::error::' + error);
  if (errors.length) process.exitCode = 1;
  else console.log('Evidence fields complete. Maintainer review is still required.');
}
