#!/usr/bin/env node
/**
 * 契约规范检查工具 (WP-IAM-SECURITY-01 FIX-E hardened)
 * 验证 OpenAPI 文档、错误码、权限码的规范性。
 *
 * 相比旧版行首 `^` 正则（对缩进 YAML 匹配 0 条目空过），本版使用 js-yaml 真实
 * 解析 YAML（自动捕获语法错误与重复键），并强制校验非空条目数、命名模式与必填字段。
 */

const fs = require('fs');
const path = require('path');
const yaml = require('js-yaml');

const ERRORS = {
  INVALID_FORMAT: 'INVALID_FORMAT',
  MISSING_FIELD: 'MISSING_FIELD',
  DUPLICATE_ENTRY: 'DUPLICATE_ENTRY',
  INVALID_PATTERN: 'INVALID_PATTERN',
  MISSING_FILE: 'MISSING_FILE',
};

const VALID_ERROR_KINDS = new Set([
  'Unauthorized',
  'Forbidden',
  'NotFound',
  'BadRequest',
  'Conflict',
  'Internal',
  'External',
  'TooManyRequests',
  'ServiceUnavailable',
]);

const HTTP_METHODS = new Set([
  'get',
  'put',
  'post',
  'delete',
  'options',
  'head',
  'patch',
  'trace',
]);

const PERMISSION_CODE_RE = /^[A-Z]+(?:_[A-Z]+)+$/;
const ERROR_CODE_RE = /^[A-Z]+(?:_[A-Z]+)*_[0-9]+$/;

function validatePermissionsYaml(filePath) {
  const errors = [];

  if (!fs.existsSync(filePath)) {
    errors.push({ file: filePath, error: ERRORS.MISSING_FILE, message: '文件不存在' });
    return errors;
  }

  let doc;
  try {
    const content = fs.readFileSync(filePath, 'utf8');
    doc = yaml.load(content);
  } catch (e) {
    errors.push({
      file: filePath,
      error: ERRORS.INVALID_FORMAT,
      message: `YAML 解析错误: ${e.message}`,
    });
    return errors;
  }

  if (!doc || typeof doc !== 'object' || !doc.permissions || typeof doc.permissions !== 'object') {
    errors.push({
      file: filePath,
      error: ERRORS.MISSING_FIELD,
      message: '缺少顶层 permissions 映射',
    });
    return errors;
  }

  const entries = Object.entries(doc.permissions);
  if (entries.length === 0) {
    errors.push({
      file: filePath,
      error: ERRORS.MISSING_FIELD,
      message: 'permissions 映射为空，禁止空契约通过检查',
    });
    return errors;
  }

  for (const [code, meta] of entries) {
    if (!PERMISSION_CODE_RE.test(code)) {
      errors.push({
        file: filePath,
        error: ERRORS.INVALID_PATTERN,
        message: `权限码格式不正确: ${code}，应为大写下划线格式（如 SERVICE_RESOURCE_ACTION）`,
      });
    }
    if (!meta || typeof meta !== 'object' || typeof meta.description !== 'string' || !meta.description.trim()) {
      errors.push({
        file: filePath,
        error: ERRORS.MISSING_FIELD,
        message: `权限码 ${code} 缺少非空 description 字段`,
      });
    }
  }

  return errors;
}

function validateErrorCodesYaml(filePath) {
  const errors = [];

  if (!fs.existsSync(filePath)) {
    errors.push({ file: filePath, error: ERRORS.MISSING_FILE, message: '文件不存在' });
    return errors;
  }

  let doc;
  try {
    const content = fs.readFileSync(filePath, 'utf8');
    doc = yaml.load(content);
  } catch (e) {
    errors.push({
      file: filePath,
      error: ERRORS.INVALID_FORMAT,
      message: `YAML 解析错误: ${e.message}`,
    });
    return errors;
  }

  if (!doc || typeof doc !== 'object' || !doc.codes || typeof doc.codes !== 'object') {
    errors.push({
      file: filePath,
      error: ERRORS.MISSING_FIELD,
      message: '缺少顶层 codes 映射',
    });
    return errors;
  }

  const entries = Object.entries(doc.codes);
  if (entries.length === 0) {
    errors.push({
      file: filePath,
      error: ERRORS.MISSING_FIELD,
      message: 'codes 映射为空，禁止空契约通过检查',
    });
    return errors;
  }

  for (const [code, meta] of entries) {
    if (!ERROR_CODE_RE.test(code)) {
      errors.push({
        file: filePath,
        error: ERRORS.INVALID_PATTERN,
        message: `错误码格式不正确: ${code}，应为 SERVICE_CATEGORY_NUMBER 格式`,
      });
    }
    if (!meta || typeof meta !== 'object') {
      errors.push({
        file: filePath,
        error: ERRORS.INVALID_FORMAT,
        message: `错误码 ${code} 定义必须为对象`,
      });
      continue;
    }
    if (typeof meta.message !== 'string' || !meta.message.trim()) {
      errors.push({
        file: filePath,
        error: ERRORS.MISSING_FIELD,
        message: `错误码 ${code} 缺少非空 message 字段`,
      });
    }
    if (typeof meta.kind !== 'string' || !VALID_ERROR_KINDS.has(meta.kind)) {
      errors.push({
        file: filePath,
        error: ERRORS.INVALID_PATTERN,
        message: `错误码 ${code} 的 kind 非法: ${String(meta.kind)}`,
      });
    }
  }

  return errors;
}

function validateOpenApiSpec(filePath) {
  const errors = [];

  if (!fs.existsSync(filePath)) {
    errors.push({ file: filePath, error: ERRORS.MISSING_FILE, message: '文件不存在' });
    return errors;
  }

  try {
    const content = fs.readFileSync(filePath, 'utf8');
    const trimmed = content.trim();
    const spec = trimmed.startsWith('{') ? JSON.parse(content) : yaml.load(content);

    if (!spec || typeof spec !== 'object') {
      errors.push({ file: filePath, error: ERRORS.INVALID_FORMAT, message: 'OpenAPI 文档为空或非对象' });
      return errors;
    }

    if (!spec.openapi) {
      errors.push({ file: filePath, error: ERRORS.MISSING_FIELD, message: '缺少 openapi 字段' });
    }

    if (!spec.info || !spec.info.title || !spec.info.version) {
      errors.push({ file: filePath, error: ERRORS.MISSING_FIELD, message: '缺少 info.title 或 info.version' });
    }

    if (!spec.paths || typeof spec.paths !== 'object') {
      errors.push({ file: filePath, error: ERRORS.MISSING_FIELD, message: '缺少 paths 字段' });
    } else {
      for (const [pathName, methods] of Object.entries(spec.paths)) {
        if (!methods || typeof methods !== 'object') continue;
        for (const [method, operation] of Object.entries(methods)) {
          if (!HTTP_METHODS.has(method.toLowerCase())) continue;
          if (!operation || typeof operation !== 'object' || Array.isArray(operation)) {
            errors.push({
              file: filePath,
              error: ERRORS.INVALID_FORMAT,
              message: `路径 ${pathName} ${method} 必须为合法操作对象`,
            });
            continue;
          }
          if (!operation.operationId) {
            errors.push({
              file: filePath,
              error: ERRORS.MISSING_FIELD,
              message: `路径 ${pathName} ${method} 缺少 operationId`,
            });
          }
          if (!operation.summary) {
            console.warn(`  ⚠️  路径 ${pathName} ${method} 缺少 summary（建议添加）`);
          }
        }
      }
    }
  } catch (e) {
    errors.push({
      file: filePath,
      error: ERRORS.INVALID_FORMAT,
      message: `OpenAPI 解析错误: ${e.message}`,
    });
  }

  return errors;
}

function generateReport(errors) {
  console.log('=== 契约规范检查报告 ===\n');

  if (errors.length === 0) {
    console.log('✅ 所有契约规范检查通过');
    return;
  }

  const errorsByFile = errors.reduce((acc, err) => {
    if (!acc[err.file]) acc[err.file] = [];
    acc[err.file].push(err);
    return acc;
  }, {});

  for (const [file, fileErrors] of Object.entries(errorsByFile)) {
    console.log(`\n## ${file}`);
    fileErrors.forEach(err => {
      const lineInfo = err.line ? ` L${err.line}` : '';
      console.log(`  ⚠️${lineInfo} - ${err.message}`);
    });
  }

  console.log(`\n总发现 ${errors.length} 个问题`);
}

function main() {
  const contractsDir = path.join(__dirname, '..', 'contracts');
  const servicesDir = path.join(__dirname, '..', 'services');

  const errors = [];

  console.log('🔍 检查权限码规范...');
  errors.push(...validatePermissionsYaml(path.join(contractsDir, 'permissions.yaml')));

  console.log('🔍 检查错误码规范...');
  errors.push(...validateErrorCodesYaml(path.join(contractsDir, 'error-codes.yaml')));

  console.log('🔍 检查 OpenAPI 规范...');
  fs.readdirSync(servicesDir, { withFileTypes: true })
    .filter(dirent => dirent.isDirectory())
    .forEach(service => {
      const openapiPath = path.join(servicesDir, service.name, 'openapi.yaml');
      if (fs.existsSync(openapiPath)) {
        errors.push(...validateOpenApiSpec(openapiPath));
      }
    });

  const appsDir = path.join(__dirname, '..', 'apps');
  if (fs.existsSync(appsDir)) {
    fs.readdirSync(appsDir, { withFileTypes: true })
      .filter(dirent => dirent.isDirectory())
      .forEach(app => {
        const openapiPath = path.join(appsDir, app.name, 'openapi.yaml');
        if (fs.existsSync(openapiPath)) {
          errors.push(...validateOpenApiSpec(openapiPath));
        }
      });
  }

  generateReport(errors);
  process.exit(errors.length > 0 ? 1 : 0);
}

if (require.main === module) {
  main();
}

module.exports = {
  ERRORS,
  validatePermissionsYaml,
  validateErrorCodesYaml,
  validateOpenApiSpec,
};
