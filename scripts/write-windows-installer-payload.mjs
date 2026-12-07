import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { parseArgs } from 'node:util';
import { verifyWindowsDistribution } from './verify-windows-distribution.mjs';

const nativeEntries = new Map([
  ['DIY_IME2.exe', 'Launcher'],
  ['bin/diy_ime2_tsf_developer.dll', 'DeveloperTip'],
  ['bin/diy-ime2-tsf-registration.exe', 'TsfRegistration'],
]);

function stableId(prefix, path) {
  return prefix + createHash('sha256').update(path.toLowerCase()).digest('hex').slice(0, 32);
}

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: { 'source-commit': { type: 'string' } },
});
assert(positionals.length === 2 && values['source-commit'],
  'usage: node write-windows-installer-payload.mjs BUNDLE_FOLDER OUTPUT.wxs --source-commit SHA');
const [folder, output] = positionals;
const manifest = verifyWindowsDistribution(folder, { sourceCommit: values['source-commit'] });
assert.equal(manifest.desktopWebview, 'webview2-evergreen');

const paths = new Set(manifest.files.map(({ path }) => path));
for (const required of [...nativeEntries.keys(), 'bin/diy-ime2-external-host.exe']) {
  assert(paths.has(required), 'installer input is missing ' + required);
}
assert(!paths.has('bin/diy_ime2_tsf_stage_c.dll'), 'a test profile is not an installer payload');
paths.add('bundle-manifest.json');

// Restrict MSI authoring to literal names. WiX and MSI interpret additional
// punctuation inside XML attributes even when it is valid in file paths.
const safeSegment = /^[A-Za-z0-9_@+ .-]+$/u;
const directories = new Set();
const rows = [];
for (const path of [...paths].sort()) {
  const segments = path.split('/');
  assert(segments.every(segment => safeSegment.test(segment)), 'unsupported MSI file name: ' + path);
  const name = segments.pop();
  const parent = segments.join('/');
  for (let count = 1; count <= segments.length; count += 1) {
    directories.add(segments.slice(0, count).join('/'));
  }
  const directoryId = parent ? stableId('Dir_', parent) : 'DeveloperFolder';
  const fileId = nativeEntries.get(path) ?? stableId('File_', path);
  rows.push('      <Component Id="' + stableId('Cmp_', path) + '" Directory="' + directoryId +
    '" Guid="*">\n' +
    '        <File Id="' + fileId + '" Name="' + name + '" Source="$(var.Payload)\\' +
    [...segments, name].join('\\') + '" KeyPath="yes" />');
  if (fileId === 'DeveloperTip') {
    rows.push('        <RegistryKey Root="HKLM" Key="Software\\Classes\\CLSID\\{B155BD94-E6CD-4E4B-8FFB-0D6CDE83ABA3}\\InprocServer32">' +
      '\n          <RegistryValue Type="string" Value="[#DeveloperTip]" />' +
      '\n          <RegistryValue Name="ThreadingModel" Type="string" Value="Apartment" />' +
      '\n        </RegistryKey>');
  }
  rows.push('      </Component>');
}

const directoryRows = [...directories].sort().map(directory => {
  const segments = directory.split('/');
  const name = segments.pop();
  const parent = segments.join('/');
  const parentId = parent ? stableId('Dir_', parent) : 'DeveloperFolder';
  return '    <DirectoryRef Id="' + parentId + '"><Directory Id="' +
    stableId('Dir_', directory) + '" Name="' + name + '" /></DirectoryRef>';
});
writeFileSync(output, [
  '<Wix xmlns="http://wixtoolset.org/schemas/v4/wxs">',
  '  <Fragment>',
  ...directoryRows,
  '    <ComponentGroup Id="DeveloperPayload">',
  ...rows,
  '    </ComponentGroup>',
  '  </Fragment>',
  '</Wix>',
  '',
].join('\n'), { encoding: 'utf8', flag: 'wx' });
