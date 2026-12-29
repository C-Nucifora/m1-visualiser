// SPDX-License-Identifier: GPL-3.0-or-later
// Run with node tests/viewer.cjs. Exercises the shipped script and Cytoscape.
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const assert = require('node:assert/strict');
const repo = path.resolve(__dirname, '..');
const cytoscape = require(path.join(repo, 'templates/cytoscape.min.js'));

function boot(graph) {
  const elements = {};
  let ready, cy;
  const document = {
    body: { classList: { add() {} } },
    getElementById(id) {
      return elements[id] ||= {
        value: '', checked: true, textContent: '', classList: { add() {} },
        listeners: {},
        addEventListener(event, callback) { this.listeners[event] = callback; },
        get valueAsNumber() { return Number(this.value); }
      };
    },
    addEventListener(event, callback) { ready = callback; }
  };
  const script = fs.readFileSync(path.join(repo, 'templates/viewer.html'), 'utf8')
    .split('<script>').at(-1).split('</script>')[0]
    .replace('/*__GRAPH_JSON__*/{"nodes":[],"edges":[]}', JSON.stringify(graph));
  vm.runInNewContext(script, {
    document,
    cytoscape(options) {
      cy = cytoscape({
        elements: JSON.parse(JSON.stringify(options.elements)),
        headless: true, layout: { name: 'preset' }
      });
      return cy;
    }
  });
  ready();
  return { cy, elements };
}

const graph = {
  nodes: [
    { id: 'Root', kind: 'group' },
    { id: 'Root.A', kind: 'channel', parent: 'Root', unit: 'rpm' },
    { id: 'Root.B', kind: 'channel', parent: 'Root' }
  ],
  edges: [{ from: 'Root.A', to: 'Root.B', kind: 'data_flow' }]
};
for (const kind of ['value', 'diff']) {
  const overlay = {
    kind, time: [0, 1, 2], start_tick: 0,
    nodes: { 'Root.A': { series: [{ num: 10 }, { num: 20 }], delta: [1, 2], max_abs_delta: 2 } },
    changed: ['Root.A']
  };
  const { cy, elements: e } = boot({ ...graph, overlay });
  try {
    cy.getElementById('Root.A').emit('tap');
    const expected = kind === 'value'
      ? ['Root.A = 10 (rpm)', 'Root.A = 20 (rpm)', 'Root.A = — (rpm)']
      : ['Root.A: 9 → 10 (Δ 1)', 'Root.A: 18 → 20 (Δ 2)', 'Root.A: — → — (Δ —)'];
    for (const tick of [0, 1, 2, 0]) {
      e.scrubber.value = String(tick);
      e.scrubber.listeners.input();
      assert.equal(e['time-readout'].textContent, `t = ${tick}`);
      assert.equal(e.readout.textContent, expected[tick], kind);
    }
    cy.getElementById('Root.B').emit('tap');
    e.scrubber.value = '1';
    e.scrubber.listeners.input();
    assert.equal(e.readout.textContent, 'Root.B');
    cy.getElementById('Root').emit('dblclick');
    cy.getElementById('Root').emit('dblclick');
    assert.equal(cy.elements('.hidden-collapse').length, 0);
  } finally {
    cy.destroy();
  }
}
console.log('viewer value/diff scrubbing, missing values, selection, collapse: passed');

for (const metadata of [{ unit: 'rpm' }, { rate_hz: 100 }]) {
  const id = 'Root.Value';
  const series = [{ bool: false }, { bool: true }, { str: '<tag>& ~~~ " α' }, { num: 2 }, { str: '' }];
  const values = ['false', 'true', '<tag>& ~~~ " α', '2', ''];
  const { cy, elements: e } = boot({
    nodes: [{ id, path: id, kind: 'channel', ...metadata }], edges: [],
    overlay: { kind: 'value', time: [0, 1, 2, 3, 4], start_tick: 0,
      external: [id], nodes: { [id]: { series } } }
  });
  try {
    const node = cy.getElementById(id);
    const base = `Value\n${metadata.unit ? '[rpm]' : '100 Hz'}\next`;
    node.emit('tap');
    for (const tick of [0, 1, 2, 3, 4, 2, 0, 3]) {
      e.scrubber.value = String(tick);
      e.scrubber.listeners.input();
      assert.equal(node.data('label'), tick === 3 ? base : `${base}\n${values[tick]}`);
      assert.equal(node.hasClass('overlay-num'), tick === 3);
      assert.equal(node.hasClass('overlay-label'), tick !== 3);
      assert.equal(node.hasClass('external'), true);
      assert.equal(e.readout.textContent, `${id} = ${values[tick]}${metadata.unit ? ' (rpm)' : ''}`);
    }
  } finally {
    cy.destroy();
  }
}
console.log('viewer literal labels preserve metadata across scrubs: passed');

const searchFixture = boot({
  nodes: [{ id: 'Root.Value', kind: 'channel' }], edges: [],
  overlay: { kind: 'value', time: [0, 1, 2], start_tick: 0,
    nodes: { 'Root.Value': { series: [{ bool: false }, { bool: true }, { num: 2 }] } } }
});
try {
  const { cy, elements: e } = searchFixture;
  const node = cy.getElementById('Root.Value');
  e.search.value = 'true';
  e.search.listeners.input();
  assert.equal(node.hasClass('dimmed'), true);
  for (const tick of [1, 0, 1, 2, 1]) {
    e.scrubber.value = String(tick);
    e.scrubber.listeners.input();
    assert.equal(node.hasClass('dimmed'), tick !== 1, `active search at tick ${tick}`);
  }
} finally {
  searchFixture.cy.destroy();
}
console.log('viewer search follows changing value labels: passed');


for (const id of ['constructor', '__proto__', 'toString']) {
  for (const cyclic of [false, true]) {
    const { cy } = boot({
      nodes: ['A', id, 'B', 'Outside'].map(id => ({ id, path: id, kind: 'channel' })),
      edges: [
        { from: 'A', to: id, kind: 'data_flow' },
        { from: id, to: 'B', kind: 'data_flow' },
        ...(cyclic ? [{ from: 'B', to: 'A', kind: 'data_flow' }] : [])
      ]
    });
    try {
      for (const [start, end, direction] of [['A', 'B', 'down'], ['B', 'A', 'up']]) {
        cy.getElementById(start).emit('tap');
        for (const target of [id, end]) {
          assert.equal(cy.getElementById(target).hasClass(`cone-${direction}`), true);
          assert.equal(cy.getElementById(target).hasClass('cone-dimmed'), false);
        }
        assert.equal(cy.getElementById('Outside').hasClass('cone-dimmed'), true);
        cy.emit('tap');
        assert.equal(cy.elements('.cone-focus,.cone-up,.cone-down,.cone-dimmed').length, 0);
      }
    } finally {
      cy.destroy();
    }
  }
}
console.log('viewer cones traverse prototype names in both directions and cycles: passed');

const sparse = boot({
  ...graph, overlay: { kind: 'value', time: [0, 1, 2, 3], external: ['Root.A'],
    nodes: { 'Root.A': {
      series: [null, { bool: false }, null, { num: 0 }],
      sources: [null, 'held_external', null, 'computed']
    } } }
});
try {
  const { cy, elements: e } = sparse;
  const node = cy.getElementById('Root.A');
  node.emit('tap');
  for (const i of [3, 2, 1, 0, 1, 2, 3]) {
    e.scrubber.value = String(i);
    e.scrubber.listeners.input();
    assert.equal(node.hasClass('external'), i === 1);
    assert.equal(node.hasClass('overlay-num'), i === 3);
    assert.equal(node.hasClass('overlay-label'), i === 1);
    assert.equal(node.data('label'), 'A\n[rpm]' + (i === 1 ? '\next\nfalse' : ''));
    assert.equal(e.readout.textContent, 'Root.A = ' + ['—', 'false', '—', '0'][i] + ' (rpm)');
  }
} finally {
  sparse.cy.destroy();
}
console.log('viewer clears old samples and tracks exact provenance: passed');

const comparison = boot({
  ...graph, overlay: { kind: 'diff', time: [0, 1, 2, 3], reference_time: 0,
    changed: ['Root.A'], nodes: { 'Root.A': {
      baseline: [{ bool: false }, { str: 'Idle' }, null, { num: 5 }],
      series: [{ bool: true }, null, { num: 0 }, { num: 2 }],
      delta: [null, null, null, -3], max_abs_delta: 3
    } } }
});
try {
  const { cy, elements: e } = comparison;
  assert.equal(e.comparison.textContent, '1 changed · reference at 0 s → current');
  const node = cy.getElementById('Root.A');
  assert.equal(node.hasClass('changed'), true);
  node.emit('tap');
  const expected = ['false → true (Δ —)', 'Idle → — (Δ —)', '— → 0 (Δ —)', '5 → 2 (Δ -3)'];
  for (const i of [0, 1, 2, 3, 0]) {
    e.scrubber.value = String(i);
    e.scrubber.listeners.input();
    assert.equal(e.readout.textContent, 'Root.A: ' + expected[i]);
  }
} finally {
  comparison.cy.destroy();
}
console.log('viewer shows both sides of sparse and nonnumeric changes: passed');

for (const kind of ['value', 'diff']) {
  const { cy, elements: e } = boot({
    ...graph,
    failure: { kind: 'regression', case: '<Output>', channel: 'Root.B', tick: 1,
      expected: 0, actual: false },
    impact: {
      changes: [{ change: 'modified', path: 'Root.A', field: 'gain', before: 1, after: 2 }],
      affected: { channels: ['Root.B'], groups: ['Root'], functions: [] },
      observed: { channels: [{ path: 'Root.B', first_tick: 2, changed_ticks: 3,
        before: 2, after: 6 }] }
    },
    overlay: { kind, time: [0, 1, 2], start_tick: 0, changed: ['Root.A'],
      nodes: { 'Root.B': { series: [null, { bool: false }, { num: 6 }],
        baseline: [null, { num: 0 }, { num: 2 }], delta: [null, null, 4] } } }
  });
  try {
    assert.equal(e['failure-summary'].textContent, 'Failed regression · <Output> · Root.B · tick 1 · expected 0 · got false');
    assert.equal(e['impact-summary'].textContent, '1 edit · 2 affected · 1 changed in run');
    const node = cy.getElementById('Root.B');
    assert.equal(node.hasClass('regression'), true);
    assert.equal(node.hasClass('observed'), true);
    assert.equal(node.hasClass('cone-dimmed'), false);
    assert.equal(cy.getElementById('Root').hasClass('cone-dimmed'), false);
    assert.equal(cy.getElementById('Root.A').hasClass('affected'), true);
    cy.getElementById('Root').emit('dblclick');
    assert.equal(node.hasClass('hidden-collapse'), true);
    e.search.value = 'not found';
    e.search.listeners.input();
    e['jump-failure'].listeners.click();
    assert.equal(node.hasClass('hidden-collapse'), false);
    assert.equal(node.hasClass('dimmed'), false);
    assert.equal(node.hasClass('cone-focus'), true);
    assert.equal(e.scrubber.value, '1');
    assert.equal(e.readout.textContent, kind === 'value' ? 'Root.B = false' : 'Root.B: 0 → false (Δ —)');
    e['next-change'].listeners.click();
    assert.equal(e['review-detail'].textContent, 'Root.A · modified gain · 1 → 2');
    e['next-change'].listeners.click();
    assert.equal(e['review-detail'].textContent, 'Root.B · tick 2 · 2 → 6 · 3 changed ticks');
    assert.equal(e.scrubber.value, '2');
    assert.equal(e.readout.textContent, kind === 'value' ? 'Root.B = 6' : 'Root.B: 2 → 6 (Δ 4)');
    cy.emit('tap');
    assert.equal(node.hasClass('cone-dimmed'), false);
  } finally {
    cy.destroy();
  }
}

const structural = boot({ ...graph, failure: { kind: 'can', case: 'No transmission', expected: [1, 2], actual: null } });
try {
  assert.equal(structural.elements['failure-summary'].textContent, 'Failed can · No transmission · expected [1,2] · got —');
  assert.equal(structural.elements['jump-failure'].disabled, true);
  assert.equal(structural.cy.nodes('.regression').length, 0);
} finally {
  structural.cy.destroy();
}
console.log('viewer finds failures and observed changes with and without a trace: passed');

const cells = boot({
  nodes: [{ id: 'Root.Engine.Boost', kind: 'table' }], edges: [],
  impact: require('./fixtures/impact-cells.json')
});
try {
  const { cy, elements: e } = cells;
  const first = 'Root.Engine.Boost · changed Body.Value[0,1,0] · "30" → "35"';
  const second = 'Root.Engine.Boost · changed Body.Value[1,0,0] · "20" → "25"';
  for (const entry of [first, second, first]) {
    e['next-change'].listeners.click();
    assert.equal(e['review-detail'].textContent, entry);
  }
  cy.getElementById('Root.Engine.Boost').emit('tap');
  assert.equal(e['review-detail'].textContent, first + ' · ' + second);
} finally {
  cells.cy.destroy();
}
console.log('viewer identifies each changed cell on the same calibration table: passed');

const limits = boot({ ...graph, impact: {
  changes: [], affected: { channels: ['Root.A'], groups: [], functions: [] },
  observed: {
    channels: [{ path: 'Root.A', first_tick: 1, changed_ticks: 1, before: 4, after: 4,
      before_source: 'held', after_source: 'computed' }],
    violations: [{ path: 'Root.A', tick: 2, rule: 'max' }]
  }
} });
try {
  const { cy, elements: e } = limits;
  assert.equal(cy.getElementById('Root.A').hasClass('regression'), true);
  assert.match(e['impact-summary'].textContent, /1 failed limit/);
  e['next-change'].listeners.click();
  assert.match(e['review-detail'].textContent, /held → computed/);
  e['next-change'].listeners.click();
  assert.equal(e['review-detail'].textContent, 'Root.A · Failed max · tick 2');
} finally {
  limits.cy.destroy();
}
console.log('viewer distinguishes sample provenance and highlights limit failures: passed');
