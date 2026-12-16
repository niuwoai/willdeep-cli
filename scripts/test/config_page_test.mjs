// 从实际页面抽出脚本，避免生成夹具与发布页面不一致；去掉启动尾部，由测试驱动宿主桥。
import { readFileSync } from 'node:fs';
import { JSDOM } from '../../web/node_modules/jsdom/lib/api.js';

const page = readFileSync(new URL('../../crates/willdeep-cli/assets/willdeep-config/ui/index.html', import.meta.url), 'utf8');
const body = page.match(/<body>([\s\S]*?)<script>/)[1];
const { window } = new JSDOM('<!doctype html><body>' + body + '</body>', { runScripts: 'outside-only' });
const { document } = window;
window.TextEncoder = TextEncoder;
const script = page.match(/<script>([\s\S]*?)<\/script>/)[1];
const startup = script.lastIndexOf("\nif (typeof document !== 'undefined' && document.readyState");
if (startup < 0) throw new Error('Config page startup boundary not found');
window.eval(script.slice(0, startup) + '\nwindow.__wd = { parseInput, commitValue, renderControl, applyPreset, currentDefaultProvider, renderLibraries, setRuleEnabled, edits, S, Lib, renderAll, afterRowChange, loadModels, buildEdits, onInput, onChange, onClick, onKeydown, modelProviderSection, instanceNameError };');

const { parseInput, commitValue, renderControl, applyPreset, currentDefaultProvider, renderLibraries, setRuleEnabled, edits, S, Lib,
  renderAll, afterRowChange, loadModels, buildEdits, onInput, onChange, onClick, onKeydown, modelProviderSection, instanceNameError } = window.__wd;

let failed = 0;
let checked = 0;
function check(label, condition) {
  checked += 1;
  if (condition) return;
  failed += 1;
  console.error('FAIL ' + label);
}
window.addEventListener('error', event => check('page has no uncaught browser errors: ' + event.message, false));

const parsed = parseInput('int', '1048576');
check('1M parses as an integer', parsed.value === 1048576);
check('blank clears an int', parseInput('int', '  ').clear === true);
check('words are rejected', !!parseInput('int', '256k').error);

// 区间跟着字段走：128 回合那次故障就是页面不看区间，存下了运行时拒绝的值。
parseInput.field = { min: 1, max: 1000 };
check('a turn count inside the range is accepted', parseInput('int', '128').value === 128);
check('a turn count past the range is rejected here', !!parseInput('int', '1001').error);
check('the rejection names both bounds', parseInput('int', '1001').error.includes('1000'));
parseInput.field = null;
check('a field without bounds still accepts any safe integer', parseInput('int', '1001').value === 1001);

const original = { present: true, value: 32768, secret: false, plaintext: null };
commitValue('providers.magpie', 'max_output_tokens', 'int', '1048576', original);
const edit = edits.get('providers.magpie\u0000max_output_tokens');
check('preset commits the exact number', edit && edit.op === 'set' && edit.value === 1048576);
commitValue('providers.magpie', 'max_output_tokens', 'int', '32768', original);
check('returning to the saved value drops the edit', !edits.has('providers.magpie\u0000max_output_tokens'));

const field = {
  type: 'int', key: 'context_window', hasValue: false, value: null,
  presets: [{ label: '32K', value: 32768 }, { label: '1M', value: 1048576 }],
};
const html = renderControl({ name: 'providers.magpie', groupID: 'providers', fields: [] }, field, 'k', 'id1', '');
check('chips show the labels', html.includes('>32K<') && html.includes('>1M<'));
check('chips carry the exact values', html.includes('data-value="32768"') && html.includes('data-value="1048576"'));

const versionField = { type: 'int', key: 'version', hasValue: false, value: null, options: [1], optionLabels: { 1: '1' } };
const versionHtml = renderControl({ name: '', groupID: 'root', fields: [] }, versionField, 'version', 'idv', '');
check('a known-values int renders as a select', versionHtml.indexOf('<select') >= 0);
check('the known value is offered', versionHtml.indexOf('value="1"') >= 0);
commitValue('', 'version', 'int', '1', { present: false, value: null, secret: false }, versionField);
const versionEdit = edits.get('\u0000version');
check('the picked version is committed as an integer', versionEdit && versionEdit.value === 1);

const row = document.createElement('div');
row.className = 'row';
row.setAttribute('data-section', 'providers.magpie');
row.setAttribute('data-key', 'max_output_tokens');
row.innerHTML = '<input data-input value="">';
document.body.appendChild(row);
S.fields.set('providers.magpie\u0000max_output_tokens', {
  section: { name: 'providers.magpie', groupID: 'providers', fields: [field], kind: 'collection' },
  field: Object.assign({}, field, { key: 'max_output_tokens' }),
});
applyPreset(row, '131072');
const stored = edits.get('providers.magpie\u0000max_output_tokens');
check('clicking a chip fills the number', stored && stored.value === 131072);

S.sections.set('', {
  name: '', fields: [{ key: 'default_provider', type: 'string', hasValue: true, value: 'magpie' }],
});
check('default model follows the saved provider', currentDefaultProvider() === 'magpie');

S.snapshot = { sections: [], collections: [], unknownKeys: [] };
S.sections.set('rules', {
  name: 'rules', groupID: 'rules', kind: 'static', editable: true,
  fields: [{ key: 'files', type: 'stringArray', hasValue: false, value: [] }],
});
Lib.skillsLoading = false;
Lib.skills = {
  ok: true,
  skills: [
    { identifier: 'demo', name: 'Demo', description: '示例技能', tier: 'standard', directory: '/home/skills/demo', editable: true },
    { identifier: 'shared', name: 'Shared <b>', description: '只读', tier: null, directory: '/home/.agents/skills/shared', editable: false },
  ],
};
Lib.rulesLoading = false;
Lib.rules = {
  ok: true, configured: [], rulesDir: '/home/rules',
  entries: [
    { name: 'agentrules.md', path: '/home/rules/agentrules.md', kind: 'file', bytes: 1024, enabled: false },
    { name: 'team', path: '/home/rules/team', kind: 'directory', bytes: null, enabled: false },
  ],
};
document.getElementById('main').innerHTML = '<div id="libraries"></div>';
setRuleEnabled('/home/rules/agentrules.md', true);
const libraries = renderLibraries();
check('editable skill offers edit and delete', libraries.includes('data-act="skill-edit"') && libraries.includes('data-act="skill-remove"'));
check('a read-only skill offers view only', libraries.includes('data-act="skill-view"'));
check('skill text is escaped', libraries.includes('Shared &lt;b&gt;') && !libraries.includes('Shared <b>'));
check('enabling a rule writes the rule-file list', edits.get('rules\u0000files').value.join() === '/home/rules/agentrules.md');
check('an enabled rule is marked and can move', libraries.includes('data-act="rule-move"') && libraries.includes('data-act="rule-disable"'));
const directoryRow = libraries.slice(libraries.indexOf('/home/rules/team'));
check('a directory rule explains itself and cannot be edited as a file',
  directoryRow.includes('data-act="rule-enable"') && !directoryRow.includes('rule-edit'));

// 只模拟宿主 config.models；页面仍走真实渲染、事件与编辑记录。
const requests = [];
window.willdeep = {
  executeCommand(command, args) {
    check('only the existing models command is used', command === 'config.models');
    return new Promise(resolve => requests.push({ args, resolve }));
  },
};
for (const [name, listener] of [['input', onInput], ['change', onChange], ['click', onClick], ['keydown', onKeydown]]) {
  document.addEventListener(name, listener);
}
const stringField = (key, value = null) => ({ key, type: 'string', value, hasValue: value !== null });
const section = (name, groupID, fields) => ({ name, groupID, fields, editable: true,
  kind: ['providers', 'subagents', 'worker_tiers'].includes(groupID) ? 'collection' : 'static',
  instance: name.includes('.') ? name.split('.').slice(1).join('.') : undefined });
const sections = [
  section('', 'root', [stringField('default_provider', 'some-im'), stringField('default_model', 'private-default')]),
  section('providers.some-im', 'providers', [stringField('api_base', 'https://one.example/v1'),
    stringField('model', 'private-default'), stringField('vision_model', 'private-vision')]),
  section('providers.other', 'providers', [stringField('api_base', 'https://two.example/v1'), stringField('model', 'other-model')]),
  section('worker_tiers.standard', 'worker_tiers', [stringField('provider_profile', 'some-im'), stringField('model', 'private-tester')]),
  section('worker_tiers.expert', 'worker_tiers', [stringField('provider_profile'), stringField('model')]),
  section('worker_tiers.advanced', 'worker_tiers', [stringField('provider_profile'), stringField('model')]),
  section('agent', 'agent', [stringField('compressor_profile', 'other'), stringField('compressor_model')]),
  section('local_model', 'local_model', [stringField('summary_model', 'local-summary')]),
];
S.snapshot = { sections, collections: ['providers', 'subagents', 'worker_tiers'].map(id => ({ id })), unknownKeys: [] };
S.added.clear();
S.removed.clear();
S.models.clear();
edits.clear();
renderAll();
const modelRow = (name, key = 'model') => document.querySelector('.row[data-section="' + name + '"][data-key="' + key + '"]');
const options = (name, key = 'model') => Array.from(modelRow(name, key).querySelector('select').options, option => option.value);
const settle = () => new Promise(resolve => setImmediate(resolve));
function change(name, key, value) {
  const control = modelRow(name, key).querySelector('[data-input]');
  control.value = value;
  control.dispatchEvent(new window.Event('change', { bubbles: true }));
}
function editField(name, key, value) {
  const field = S.fields.get(name + '\u0000' + key).field;
  commitValue(name, key, field.type, value, { present: field.hasValue, value: field.value, secret: false });
  afterRowChange(name, key);
}
check('models load automatically and share provider requests', requests.length === 2);
check('tester shows a model select while loading', !!modelRow('worker_tiers.standard').querySelector('select'));
check('tester loading state is visible', modelRow('worker_tiers.standard').textContent.includes('正在加载'));
requests.find(request => request.args.section === 'providers.some-im').resolve({ ok: true, models: ['listed', 'vision-listed'] });
requests.find(request => request.args.section === 'providers.other').resolve({ ok: true, models: ['other-model'] });
await settle();
check('tester uses its explicitly selected provider', options('worker_tiers.standard').includes('listed'));
check('unlisted saved model remains selected', modelRow('worker_tiers.standard').querySelector('select').value === 'private-tester');
check('worker tier without a profile uses the default provider', options('worker_tiers.advanced').includes('listed'));
check('subagent without a profile uses the default provider', options('worker_tiers.expert').includes('listed'));
check('compressor uses its own profile', options('agent', 'compressor_model').includes('other-model') &&
  !options('agent', 'compressor_model').includes('listed'));
check('vision model uses the containing provider', options('providers.some-im', 'vision_model').includes('vision-listed'));
check('default model refreshes with provider candidates', options('', 'default_model').includes('listed'));
check('local summary keeps its own address and input', !!modelRow('local_model', 'summary_model').querySelector('input'));
check('loading and displaying candidates do not create edits', buildEdits().length === 0);
check('empty model remains empty rather than selecting a candidate', modelRow('worker_tiers.advanced').querySelector('select').value === '');
change('worker_tiers.standard', 'model', 'listed');
change('worker_tiers.standard', 'provider_profile', 'other');
check('switching the provider changes candidates', options('worker_tiers.standard').includes('other-model') &&
  !options('worker_tiers.standard').includes('vision-listed'));
check('switching provider preserves a dirty model', modelRow('worker_tiers.standard').querySelector('select').value === 'listed' &&
  edits.get('worker_tiers.standard\u0000model').value === 'listed');
change('', 'default_provider', 'other');
check('default provider changes inherited worker candidates', options('worker_tiers.advanced').includes('other-model') &&
  !options('worker_tiers.advanced').includes('listed'));
change('worker_tiers.advanced', 'provider_profile', 'some-im');
check('worker profile overrides the default', options('worker_tiers.advanced').includes('listed'));
change('worker_tiers.advanced', 'provider_profile', '');
check('clearing worker profile restores provider inheritance', options('worker_tiers.advanced').includes('other-model'));
change('agent', 'compressor_profile', 'some-im');
check('compressor profile change refreshes its model candidates', options('agent', 'compressor_model').includes('listed'));
change('agent', 'compressor_profile', '');
check('clearing compressor profile uses the default provider', options('agent', 'compressor_model').includes('other-model'));
change('worker_tiers.standard', 'model', '');
check('clearing a saved model keeps the original unset semantics', edits.get('worker_tiers.standard\u0000model').op === 'unset');
check('a cleared model is still blank after rerender', modelRow('worker_tiers.standard').querySelector('select').value === '');

// 端点变更使旧请求失效；新回包先完成时，旧回包不能覆盖缓存及依赖行。
const oldLoad = loadModels('providers.other');
const stale = requests.at(-1);
editField('providers.other', 'api_base', 'https://new.example/v1');
const fresh = requests.at(-1);
check('endpoint change starts a replacement request', fresh !== stale && fresh.args.api_base === 'https://new.example/v1');
fresh.resolve({ ok: true, models: ['fresh-model'] });
await settle();
stale.resolve({ ok: true, models: ['stale-model'] });
await oldLoad;
check('stale responses cannot replace the current provider cache', S.models.get('providers.other').models.join() === 'fresh-model');
check('stale responses cannot replace dependent candidates', options('worker_tiers.standard').includes('fresh-model') &&
  !options('worker_tiers.standard').includes('stale-model'));

const switchedLoad = loadModels('providers.other');
change('worker_tiers.standard', 'provider_profile', 'some-im');
requests.at(-1).resolve({ ok: true, models: ['late-other-model'] });
await switchedLoad;
check('a response for the previous provider cannot change the current list', options('worker_tiers.standard').includes('listed') &&
  !options('worker_tiers.standard').includes('late-other-model'));
change('worker_tiers.standard', 'provider_profile', 'other');

// 手输每次 input 都记编辑，异步列表刷新不会丢失尚未失焦的自定义模型和光标。
modelRow('worker_tiers.standard').querySelector('[data-act="toggle-model-input"]').click();
let manual = modelRow('worker_tiers.standard').querySelector('[data-model-manual]');
manual.focus();
manual.value = 'hidden-virtual-model';
manual.setSelectionRange(6, 6);
manual.dispatchEvent(new window.Event('input', { bubbles: true }));
const failingLoad = loadModels('providers.other');
requests.at(-1).resolve({ ok: false, message: 'upstream unavailable' });
await failingLoad;
manual = modelRow('worker_tiers.standard').querySelector('[data-model-manual]');
check('failed lookup keeps an active custom-model edit', manual.value === 'hidden-virtual-model' &&
  edits.get('worker_tiers.standard\u0000model').value === 'hidden-virtual-model');
check('async refresh preserves manual focus and cursor', document.activeElement === manual && manual.selectionStart === 6);
check('lookup failure is explicit', modelRow('worker_tiers.standard').textContent.includes('upstream unavailable'));
modelRow('worker_tiers.standard').querySelector('[data-act="toggle-model-input"]').click();
check('custom model remains selectable after returning to the list', modelRow('worker_tiers.standard').querySelector('select').value === 'hidden-virtual-model');
const emptyLoad = loadModels('providers.other');
requests.at(-1).resolve({ ok: true, models: [] });
await emptyLoad;
check('an empty response is explicit and has a manual fallback', modelRow('worker_tiers.standard').textContent.includes('接口未返回可用模型') &&
  !modelRow('worker_tiers.standard').querySelector('[data-act="toggle-model-input"]').disabled);
S.removed.add('providers.other');
afterRowChange('', 'default_provider');
check('removed providers do not leave cached candidates on dependents', !options('worker_tiers.standard').includes('fresh-model') &&
  modelRow('worker_tiers.standard').textContent.includes('提供商不存在'));
S.removed.clear();
const tester = sections.find(sec => sec.name === 'worker_tiers.standard');
tester.editable = false;
renderAll();
check('read-only model controls and actions stay disabled', Array.from(modelRow('worker_tiers.standard').querySelectorAll('select, button')).every(control => control.disabled));
check('unknown model names outside supported settings remain ordinary fields', modelProviderSection({ groupID: 'other' }, stringField('model')) === null);

const nav = document.getElementById('toc');
const links = [...nav.querySelectorAll('[data-target]')];
check('configuration navigation has an accessible label and decorative icons',
  !!nav.getAttribute('aria-label') && !!links[0].querySelector('svg[aria-hidden="true"]'));
check('configuration page has a localized title', document.querySelector('h1').textContent === document.title);
const destination = document.getElementById(links[1].dataset.target);
let scrolled = false;
destination.scrollIntoView = () => { scrolled = true; };
links[1].click();
check('category jump moves focus to its heading and marks a single current location',
  scrolled && destination.contains(document.activeElement) && links[1].getAttribute('aria-current') === 'location' &&
  nav.querySelectorAll('[aria-current]').length === 1);
const search = document.getElementById('search');
search.value = 'no-match-in-the-fixture';
search.dispatchEvent(new window.Event('input', { bubbles: true }));
check('search empty state is visible and unavailable categories do not remain interactive',
  !document.querySelector('[data-filter-empty]').hidden && links.every(link => link.hidden));
search.value = '';
search.dispatchEvent(new window.Event('input', { bubbles: true }));
check('clearing search restores category navigation and removes the empty state',
  document.querySelector('[data-filter-empty]').hidden && links.some(link => !link.hidden));

// The suggestion is informational: root-route gateways remain usable exactly as entered.
const baseSection = 'providers.lan-fixture';
const baseFields = [
  { ...stringField('provider', 'openai-compatible'), type: 'enum', options: ['openai-compatible', 'anthropic'] },
  stringField('api_base', 'http://gateway.example:11435'),
];
S.snapshot = { sections: [section(baseSection, 'providers', baseFields)], collections: [{ id: 'providers' }], unknownKeys: [] };
S.models.clear();
edits.clear();
renderAll();
const baseField = () => modelRow(baseSection, 'api_base').querySelector('[data-input]');
const baseHint = () => modelRow(baseSection, 'api_base').querySelector('[data-base-path-hint]');
check('an OpenAI-compatible origin shows a /v1 suggestion under the address', !!baseHint() && !baseHint().hidden && baseHint().textContent.includes('/v1'));
check('the hint is associated with the input and does not create edits', !!baseHint() && baseField().getAttribute('aria-describedby') === baseHint().id && buildEdits().length === 0);
const baseInput = baseField();
baseInput.focus();
for (const [value, visible] of [
  ['https://gateway.example/', true], ['http://[::1]:11435', true],
  ['https://gateway.example/v1', false], ['https://gateway.example/custom/api', false],
  ['https://gateway.example/.', false], ['https://gateway.example?fixture=1', false],
  ['http://synthetic@host.example', false], ['http://host.example:99999', false], ['host.example', false], ['', false],
]) {
  baseInput.value = value;
  baseInput.dispatchEvent(new window.Event('input', { bubbles: true }));
  check('only plain valid HTTP origins get the live hint: ' + value,
    !!baseHint() && baseHint().hidden === !visible && baseInput.value === value);
}
check('typing updates the hint without stealing focus or committing', document.activeElement === baseInput && buildEdits().length === 0);
change(baseSection, 'api_base', 'http://custom.example:1234/');
check('saving a root address preserves the exact value', buildEdits().some(edit => edit.key === 'api_base' && edit.value === 'http://custom.example:1234/'));
change(baseSection, 'provider', 'anthropic');
check('native Anthropic roots do not get an OpenAI-compatible hint', !!baseHint() && baseHint().hidden);
change(baseSection, 'provider', 'openai-compatible');
check('switching back to OpenAI-compatible restores the suggestion', !!baseHint() && !baseHint().hidden);

S.snapshot = { sections, collections: [{ id: 'providers' }, { id: 'subagents' }], unknownKeys: [] };
// The subagent model field migrates the legacy value into an ordered pool.
const poolSection = section('subagents.generalist', 'subagents', [stringField('provider_profile', 'some-im'),
  stringField('model', 'private-legacy'), { key: 'models', type: 'stringArray', hasValue: false, value: [] },
  { key: 'model_selection', type: 'enum', hasValue: false, value: 'round_robin', options: ['round_robin', 'random'] }]);
sections.push(poolSection);
edits.clear();
S.models.set('providers.some-im', { models: ['listed', 'another'], protocols: {}, loading: false });
renderAll();
const poolRow = () => modelRow('subagents.generalist', 'models');
const poolEdit = () => edits.get('subagents.generalist\u0000models');
check('legacy model is visible as a removable tag', poolRow().querySelector('[data-act="remove-model"]').textContent.includes('private-legacy'));
check('worker model checklist is expanded by default', poolRow().querySelector('details').open);
check('legacy scalar control is hidden', modelRow('subagents.generalist') === null);
const choice = value => Array.from(poolRow().querySelectorAll('[data-model-choice]')).find(el => el.value === value);
choice('listed').checked = true;
choice('listed').dispatchEvent(new window.Event('change', { bubbles: true }));
check('checking appends after the legacy model', poolEdit().value.join() === 'private-legacy,listed');
check('editing a list removes the obsolete scalar value', edits.get('subagents.generalist\u0000model').op === 'unset');
let poolInput = poolRow().querySelector('[data-model-add]');
poolInput.value = ' custom/private ';
poolInput.focus();
poolInput.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
check('Enter adds a trimmed custom model', poolEdit().value.join() === 'private-legacy,listed,custom/private');
poolRow().querySelector('[data-model-add]').value = 'listed';
poolRow().querySelector('[data-act="add-model"]').click();
check('adding a duplicate leaves its original position', poolEdit().value.join() === 'private-legacy,listed,custom/private');
const customTag = Array.from(poolRow().querySelectorAll('[data-act="remove-model"]')).find(el => el.dataset.value === 'custom/private');
customTag.click();
check('removing one tag preserves other selections and order', poolEdit().value.join() === 'private-legacy,listed');
poolRow().querySelector('details').open = true;
poolInput = poolRow().querySelector('[data-model-add]');
poolInput.value = 'pending-private'; poolInput.focus();
afterRowChange('subagents.generalist', 'provider_profile');
check('rerenders preserve pending manual input and focus', poolRow().querySelector('[data-model-add]').value === 'pending-private' && document.activeElement.hasAttribute('data-model-add'));
check('rerenders preserve the open model checklist', poolRow().querySelector('details').open);
poolRow().querySelector('details').open = false;
afterRowChange('subagents.generalist', 'provider_profile');
check('rerenders preserve a manually collapsed model checklist', !poolRow().querySelector('details').open);
poolRow().querySelector('[data-act="revert"]').click();
check('reverting the pool restores the old scalar too', !poolEdit() && !edits.has('subagents.generalist\u0000model') && poolRow().textContent.includes('private-legacy'));
poolRow().querySelector('[data-act="remove-model"]').click();
check('clearing the final tag cannot resurrect the old scalar', !poolRow().querySelector('[data-act="remove-model"]') && edits.get('subagents.generalist\u0000model').op === 'unset');
check('clearing only the legacy scalar still marks the pool dirty and offers undo', poolRow().classList.contains('dirty') && !!poolRow().querySelector('[data-act="revert"]'));
change('subagents.generalist', 'model_selection', 'random');
check('selection mode is saved independently', edits.get('subagents.generalist\u0000model_selection').value === 'random');
poolSection.editable = false; renderAll();
check('read-only pools disable tags, checkboxes and manual input', Array.from(poolRow().querySelectorAll('input, button')).every(el => el.disabled));

// A policy choice is independent of a role binding. Switching executors
// should neither query WillDeep providers nor drop the user's model pool.
const policy = key => ({ key, type: 'enum', value: 'ask', hasValue: false, options: ['off', 'ask', 'auto'],
  optionLabels: { off: '禁止使用', ask: '仅按本次明确指令', auto: '允许主模型自动派工' } });
const binding = { key: 'external_executor', type: 'enum', value: null, hasValue: false, options: ['claude', 'codex', 'agy', 'antigravity'] };
const reviewer = 'subagents.reviewer';
S.snapshot = { sections: [
  section('external_agents', 'external_agents', [policy('claude'), policy('codex'), policy('agy'), stringField('claude_model'), stringField('codex_model'), stringField('agy_model')]),
  section(reviewer, 'subagents', [binding, stringField('external_agent'), stringField('provider_profile', 'other'),
    stringField('model', 'legacy'), { key: 'models', type: 'stringArray', hasValue: true, value: ['pool-a'] }]),
  section('subagents.ops_runner', 'subagents', [binding]),
], collections: [{ id: 'subagents' }], unknownKeys: [] };
edits.clear();
renderAll();
check('implicit external mode names the conservative default', modelRow('external_agents', 'codex').querySelector('select').selectedOptions[0].textContent.includes('仅按本次明确指令'));
check('default policy creates no edits and ops_runner has no executor selector', !buildEdits().length && !modelRow('subagents.ops_runner', 'external_executor'));
check('native and all built-in external executors appear once', options(reviewer, 'external_executor').join(',') === ',claude,codex,agy');
change('external_agents', 'claude', 'auto');
change('external_agents', 'codex', 'auto');
change('external_agents', 'agy', 'off');
change('external_agents', 'codex_model', 'private/coder');
change(reviewer, 'external_executor', 'codex');
check('a role can specify an external model without a provider or agy options', modelRow(reviewer).querySelector('input').value === 'legacy' &&
  !modelRow(reviewer, 'models') && !modelRow(reviewer, 'provider_profile') && !modelRow(reviewer, 'external_agent'));
check('Claude, Codex and agy permissions persist independently of the binding', buildEdits().map(e => e.section + '.' + e.key + '=' + e.value).join(',') ===
  'external_agents.claude=auto,external_agents.codex=auto,external_agents.agy=off,external_agents.codex_model=private/coder,subagents.reviewer.external_executor=codex');
change(reviewer, 'external_executor', 'agy');
check('agy exposes its dedicated controls', !!modelRow(reviewer, 'external_agent'));
change(reviewer, 'external_executor', '');
check('returning to native restores the saved pool untouched', modelRow(reviewer, 'models').textContent.includes('pool-a') &&
  !modelRow(reviewer) && !buildEdits().some(e => e.section === reviewer));
binding.value = 'antigravity'; binding.hasValue = true; renderAll();
check('legacy agy alias remains selected without a migration edit', modelRow(reviewer, 'external_executor').querySelector('select').value === 'antigravity' &&
  !!modelRow(reviewer, 'external_agent') && !buildEdits().some(e => e.section === reviewer));
check('adding external CLI name as a subagent profile is blocked in UI', !!instanceNameError('subagents', 'agy') && !!instanceNameError('subagents', 'claude') && !instanceNameError('subagents', 'tester'));

if (failed) {
  console.error(failed + ' page check(s) failed');
  process.exit(1);
}
console.log('config page checks passed (' + checked + ' checks)');
window.close();
