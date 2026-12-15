const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const dir = process.argv[2];
const specPath = path.join(dir, 'openapi.json');
const raw = fs.readFileSync(specPath);
const j = JSON.parse(raw.toString('utf8'));
const hash = crypto.createHash('sha256').update(raw).digest('hex');

const targets = [
  ['/api/info', 'get'],
  ['/api/location', 'get'],
  ['/api/session', 'get'],
  ['/api/session', 'post'],
  ['/api/session/active', 'get'],
  ['/api/session/{sessionID}', 'get'],
  ['/api/session/{sessionID}/view', 'post'],
  ['/api/session/{sessionID}/message', 'get'],
  ['/api/session/{sessionID}/prompt', 'post'],
  ['/api/session/{sessionID}/inbox', 'get'],
  ['/api/session/{sessionID}/inbox/{inboxID}', 'delete'],
  ['/api/session/{sessionID}/inbox/{inboxID}', 'patch'],
  ['/api/session/{sessionID}/permission', 'get'],
  ['/api/session/{sessionID}/permission', 'post'],
  ['/api/session/{sessionID}/permission/{requestID}', 'get'],
  ['/api/session/{sessionID}/permission/{requestID}/reply', 'post'],
  ['/api/permission/request', 'get'],
  ['/api/session/{sessionID}/form', 'get'],
  ['/api/session/{sessionID}/form', 'post'],
  ['/api/session/{sessionID}/form/{formID}', 'get'],
  ['/api/session/{sessionID}/form/{formID}', 'delete'],
  ['/api/session/{sessionID}/form/{formID}/reply', 'post'],
  ['/api/form', 'get'],
  ['/api/event', 'get'],
];

function refName(schema) {
  if (!schema) return undefined;
  if (schema.$ref) return schema.$ref.split('/').pop();
  if (schema.anyOf) return { anyOf: schema.anyOf.map(refName) };
  if (schema.oneOf) return { oneOf: schema.oneOf.map(refName) };
  return schema.type;
}

function paramSummary(p) {
  return {
    name: p.name,
    in: p.in,
    required: p.required === true,
    schema: p.schema ? {
      type: p.schema.type,
      format: p.schema.format,
      enum: p.schema.enum,
      default: p.schema.default,
      minimum: p.schema.minimum,
      maximum: p.schema.maximum,
      ref: p.schema.$ref ? p.schema.$ref.split('/').pop() : undefined,
      items: p.schema.items ? refName(p.schema.items) : undefined,
    } : undefined,
    description: p.description,
  };
}

function bodySummary(op) {
  if (!op.requestBody) return undefined;
  const content = op.requestBody.content || {};
  const out = { required: op.requestBody.required === true, content: {} };
  for (const [ct, c] of Object.entries(content)) {
    out.content[ct] = {
      schemaRef: c.schema && c.schema.$ref ? c.schema.$ref.split('/').pop() : undefined,
      schemaType: c.schema && c.schema.type,
      required: c.schema && c.schema.required,
      properties: c.schema && c.schema.properties ? Object.fromEntries(Object.entries(c.schema.properties).map(([k, v]) => [k, refName(v)])) : undefined,
    };
  }
  return out;
}

function responseSummary(op) {
  const out = {};
  for (const [code, r] of Object.entries(op.responses || {})) {
    const content = r.content || {};
    const json = content['application/json'];
    out[code] = {
      description: r.description,
      schema: json ? refName(json.schema) : undefined,
      properties: json && json.schema && json.schema.properties
        ? Object.fromEntries(Object.entries(json.schema.properties).map(([k, v]) => [k, refName(v)]))
        : undefined,
    };
  }
  return out;
}

const subset = {
  source: 'GET /openapi.json from isolated OpenCode 2.2.0 service',
  openapi: j.openapi,
  info: j.info,
  schemaSha256: hash,
  security: j.security,
  securitySchemes: j.components && j.components.securitySchemes,
  operations: [],
  schemas: {},
};
const wantedSchemas = new Set();

function collectRefs(node) {
  if (!node || typeof node !== 'object') return;
  if (node.$ref && node.$ref.startsWith('#/components/schemas/')) wantedSchemas.add(node.$ref.split('/').pop());
  for (const v of Object.values(node)) collectRefs(v);
}

for (const [p, m] of targets) {
  const op = j.paths[p] && j.paths[p][m];
  if (!op) { subset.operations.push({ path: p, method: m, missing: true }); continue; }
  const entry = {
    path: p,
    method: m,
    operationId: op.operationId,
    summary: op.summary,
    tags: op.tags,
    parameters: (op.parameters || []).map(paramSummary),
    requestBody: bodySummary(op),
    responses: responseSummary(op),
  };
  subset.operations.push(entry);
  collectRefs(op);
}

function schemaSummary(name, depth = 0, seen = new Set()) {
  const s = j.components.schemas[name];
  if (!s) return { missing: true };
  if (seen.has(name) || depth > 2) return { ref: name, depth };
  seen.add(name);
  const out = { type: s.type, required: s.required, enum: s.enum, description: s.description };
  if (s.anyOf || s.oneOf) out.variants = (s.anyOf || s.oneOf).map((v) => refName(v));
  if (s.properties) {
    out.properties = {};
    for (const [k, v] of Object.entries(s.properties)) {
      const summary = { ref: v.$ref ? v.$ref.split('/').pop() : undefined, type: v.type, format: v.format, enum: v.enum };
      if (v.items) summary.items = { ref: v.items.$ref ? v.items.$ref.split('/').pop() : undefined, type: v.items.type };
      out.properties[k] = summary;
      collectRefs(v);
    }
  }
  return out;
}

let changed = true;
while (changed) {
  changed = false;
  for (const name of [...wantedSchemas]) {
    if (subset.schemas[name]) continue;
    subset.schemas[name] = schemaSummary(name);
    changed = true;
  }
}

fs.writeFileSync(path.join(dir, 'contract_subset.json'), JSON.stringify(subset, null, 2));
console.log('schemaSha256=' + hash);
console.log('operations=' + subset.operations.length);
console.log('schemas=' + Object.keys(subset.schemas).length);
for (const op of subset.operations) {
  console.log(`\n## ${op.method.toUpperCase()} ${op.path}  [${op.operationId}]`);
  if (op.missing) { console.log('  MISSING'); continue; }
  if (op.parameters && op.parameters.length) for (const p of op.parameters) console.log(`  param ${p.in}:${p.name}${p.required ? ' required' : ''} ${JSON.stringify(p.schema)}`);
  if (op.requestBody) console.log('  body ' + JSON.stringify(op.requestBody));
  console.log('  responses ' + JSON.stringify(op.responses));
}
