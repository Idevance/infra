#!/usr/bin/env node
/**
 * 从 error-codes.yaml 和 permissions.yaml 生成 TypeScript 类型
 * 输出：packages/contracts/src/error-codes.ts 和 permissions.ts
 */

const fs = require('fs');
const path = require('path');
const yaml = require('js-yaml');

function parseYaml(content) {
  const doc = yaml.load(content);
  if (!doc || typeof doc !== 'object') {
    throw new Error('invalid contract YAML document');
  }
  return {
    version: doc.version,
    codes: doc.codes && typeof doc.codes === 'object' ? doc.codes : {},
    permissions: doc.permissions && typeof doc.permissions === 'object' ? doc.permissions : {},
  };
}

function generateTsErrors(data) {
  const codes = Object.keys(data.codes);
  return [
    '// Auto-generated from contracts/error-codes.yaml',
    '// DO NOT EDIT MANUALLY',
    '',
    'export type ErrorCode =',
    ...codes.map(c => `  | '${c}'`),
    ';',
    '',
    'export const ErrorMessages: Record<ErrorCode, string> = {',
    ...Object.entries(data.codes).map(([c, i]) => `  '${c}': '${i.message}',`),
    '};',
  ].join('\n');
}

function generateTsPerms(data) {
  const perms = Object.keys(data.permissions);
  return [
    '// Auto-generated from contracts/permissions.yaml',
    '// DO NOT EDIT MANUALLY',
    '',
    'export type PermissionCode =',
    ...perms.map(p => `  | '${p}'`),
    ';',
    '',
    'export const PermissionDescriptions: Record<PermissionCode, string> = {',
    ...Object.entries(data.permissions).map(([p, i]) => `  '${p}': '${i.description}',`),
    '};',
  ].join('\n');
}

function main() {
  // 输出目标：@idevance/contracts 包
  const contractsDir = path.resolve(__dirname, '../../packages/contracts/src');
  if (!fs.existsSync(contractsDir)) {
    console.log('packages/contracts directory not found, skipping TypeScript generation');
    console.log('To enable: create packages/contracts/src/ directory');
    return;
  }

  const errorYaml = fs.readFileSync(path.resolve(__dirname, '../error-codes.yaml'), 'utf8');
  const permYaml = fs.readFileSync(path.resolve(__dirname, '../permissions.yaml'), 'utf8');

  const errorData = parseYaml(errorYaml);
  const permData = parseYaml(permYaml);

  fs.writeFileSync(
    path.join(contractsDir, 'error-codes.ts'),
    generateTsErrors(errorData)
  );
  fs.writeFileSync(
    path.join(contractsDir, 'permissions.ts'),
    generateTsPerms(permData)
  );

  console.log('Generated TypeScript contracts');
}

main();