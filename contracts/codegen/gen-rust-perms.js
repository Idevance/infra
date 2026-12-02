#!/usr/bin/env node
/**
 * 从 permissions.yaml 生成 Rust 权限码常量模块
 * 输出：libs/authz/src/perms.rs
 */

const fs = require('fs');
const path = require('path');
const yaml = require('js-yaml');

function parseYaml(content) {
  const doc = yaml.load(content);
  if (!doc || typeof doc !== 'object' || !doc.permissions || typeof doc.permissions !== 'object') {
    throw new Error('permissions.yaml must define a top-level `permissions` mapping');
  }
  return { version: doc.version, permissions: doc.permissions };
}

function generateRust(data) {
  const perms = Object.entries(data.permissions);
  const lines = [
    '// Auto-generated from contracts/permissions.yaml',
    '// DO NOT EDIT MANUALLY',
    '',
    '/// Permission code constants',
    "#[allow(clippy::module_inception)]",
    "pub mod perms {",
  ];

  for (const [perm, info] of perms) {
    lines.push(`    /// ${info.description}`);
    lines.push(`    pub const ${perm}: &str = "${perm}";`);
  }

  lines.push('}');
  lines.push('');

  // 生成检查函数
  lines.push('/// Check if permission code is valid');
  lines.push('pub fn is_valid(perm: &str) -> bool {');
  lines.push('    matches!(');
  lines.push('        perm,');
  for (let i = 0; i < perms.length; i++) {
    const [perm, _] = perms[i];
    if (i === 0) {
      lines.push(`        "${perm}"`);
    } else {
      lines.push(`            | "${perm}"`);
    }
  }
  lines.push('    )');
  lines.push('}');
  lines.push('');

  return lines.join('\n');
}

function main() {
  const yamlPath = path.resolve(__dirname, '../permissions.yaml');
  const outputPath = path.resolve(__dirname, '../../libs/authz/src/perms.rs');

  const yamlContent = fs.readFileSync(yamlPath, 'utf8');
  const data = parseYaml(yamlContent);
  const rustCode = generateRust(data);

  fs.writeFileSync(outputPath, rustCode);
  console.log(`Generated ${outputPath}`);
}

main();