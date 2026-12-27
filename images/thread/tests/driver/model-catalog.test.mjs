import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

// Offline subset of rust-v0.163.0/codex-rs/protocol/src/openai_models.rs:
// ModelInfo's non-Option fields without serde(default), TruncationPolicyConfig, and
// ModelsResponse::deserialize_model_infos_with_legacy_base's instruction requirement.
// Source: https://github.com/openai/codex/blob/rust-v0.163.0/codex-rs/protocol/src/openai_models.rs
const catalog = JSON.parse(readFileSync(new URL('mock-models.json', import.meta.url), 'utf8'));
const required = {
  slug: 'string', display_name: 'string', supported_reasoning_levels: 'array',
  shell_type: 'string', visibility: 'string', supported_in_api: 'boolean', priority: 'number',
  support_verbosity: 'boolean', truncation_policy: 'object', experimental_supported_tools: 'array',
};
function validate(value) {
  assert.ok(Array.isArray(value.models) && value.models.length > 0, 'models array');
  for (const model of value.models) {
    for (const [key, type] of Object.entries(required)) {
      assert.ok(type === 'array' ? Array.isArray(model[key]) :
        model[key] !== null && typeof model[key] === type, `ModelInfo.${key}`);
    }
    assert.ok(Number.isInteger(model.priority), 'priority i32');
    assert.ok(model.priority >= -2147483648 && model.priority <= 2147483647, 'priority i32 range');
    assert.ok(['unified_exec', 'default', 'local', 'shell_command', 'disabled'].includes(model.shell_type), 'shell_type');
    assert.ok(['list', 'hide', 'none'].includes(model.visibility), 'visibility');
    assert.ok(['bytes', 'tokens'].includes(model.truncation_policy.mode), 'truncation_policy.mode');
    assert.ok(Number.isSafeInteger(model.truncation_policy.limit), 'truncation_policy.limit');
    assert.ok(model.experimental_supported_tools.every(v => typeof v === 'string'), 'experimental_supported_tools');
    assert.ok(typeof model.base_instructions === 'string' ||
      typeof model.model_messages?.instructions_template === 'string',
    'base_instructions or model_messages.instructions_template is required');
    if (model.apply_patch_tool_type != null) assert.equal(model.apply_patch_tool_type, 'freeform');
    if (model.tool_mode != null) assert.ok(['direct', 'code_mode', 'code_mode_only'].includes(model.tool_mode));
  }
}

test('the test catalog satisfies pinned Codex ModelInfo and ModelsResponse requirements', () => validate(catalog));
test('missing required fields and the CI-run-2 missing instructions are caught offline', () => {
  for (const key of Object.keys(required)) {
    const broken = structuredClone(catalog);
    delete broken.models[0][key];
    assert.throws(() => validate(broken), new RegExp(key));
  }
  const broken = structuredClone(catalog);
  delete broken.models[0].base_instructions;
  delete broken.models[0].model_messages;
  assert.throws(() => validate(broken), /instructions_template/);
  broken.models[0].base_instructions = 'Fictional legacy instructions.';
  validate(broken);
});
test('the fictional model retains freeform patch and the test config enables update_plan', () => {
  const model = catalog.models.find(m => m.slug === 'gpt-mock');
  assert.equal(model.apply_patch_tool_type, 'freeform');
  assert.equal(model.tool_mode, 'direct');
  assert.equal(model.shell_type, 'unified_exec');
  assert.match(readFileSync(new URL('lib.sh', import.meta.url), 'utf8'), /\[tools\.update_plan\]\s*enabled = true/);
});
