'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const {
  validatePermissionsYaml,
  validateErrorCodesYaml,
  validateOpenApiSpec,
} = require('./check-spec');

function writeTmp(name, content) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'check-spec-test-'));
  const file = path.join(dir, name);
  fs.writeFileSync(file, content, 'utf8');
  return file;
}

test('validatePermissionsYaml catches indented bad pattern, duplicate key, and empty map', () => {
  const badIndented = writeTmp(
    'permissions.yaml',
    'version: "1.0.0"\npermissions:\n  bad_lowercase:\n    description: "oops"\n  SINGLE:\n    description: "single"\n'
  );
  const errs = validatePermissionsYaml(badIndented);
  assert.ok(errs.length >= 2, `expected >=2 errors for indented bad perms, got ${JSON.stringify(errs)}`);

  const dup = writeTmp(
    'permissions.yaml',
    'version: "1.0.0"\npermissions:\n  IAM_USER_READ:\n    description: "a"\n  IAM_USER_READ:\n    description: "b"\n'
  );
  const dupErrs = validatePermissionsYaml(dup);
  assert.ok(dupErrs.length >= 1, 'duplicate YAML key must be caught');

  const empty = writeTmp('permissions.yaml', 'version: "1.0.0"\npermissions: {}\n');
  assert.ok(validatePermissionsYaml(empty).length >= 1, 'empty permissions map must fail');
});

test('validateErrorCodesYaml catches missing keys (duplicated mapping key) and bad kind/pattern', () => {
  const broken = writeTmp(
    'error-codes.yaml',
    'version: "1.0.0"\ncodes:\n  FILE_DELETE_4002:\n    message: "file delete failed"\n    kind: Internal\n    message: "orphan"\n    kind: NotFound\n'
  );
  const brokenErrs = validateErrorCodesYaml(broken);
  assert.ok(brokenErrs.length >= 1, 'duplicated mapping key must fail');

  const badKind = writeTmp(
    'error-codes.yaml',
    'version: "1.0.0"\ncodes:\n  IAM_AUTH_ABC:\n    message: "x"\n    kind: BogusKind\n'
  );
  const badKindErrs = validateErrorCodesYaml(badKind);
  assert.ok(badKindErrs.length >= 2, 'bad code pattern and bogus kind must both fail');
});

test('validateOpenApiSpec ignores Path Item parameters/servers and rejects null operation', () => {
  const validWithParams = writeTmp(
    'openapi.yaml',
    [
      'openapi: 3.1.0',
      'info:',
      '  title: Test',
      '  version: 1.0.0',
      'paths:',
      '  /items:',
      '    parameters:',
      '      - name: id',
      '        in: query',
      '    get:',
      '      operationId: list_items',
      '      summary: list items',
    ].join('\n')
  );
  assert.deepEqual(validateOpenApiSpec(validWithParams), []);

  const nullOp = writeTmp(
    'openapi.yaml',
    'openapi: 3.1.0\ninfo:\n  title: Test\n  version: 1.0.0\npaths:\n  /items:\n    get: null\n'
  );
  assert.ok(validateOpenApiSpec(nullOp).length >= 1, 'null operation must fail gracefully');
});
