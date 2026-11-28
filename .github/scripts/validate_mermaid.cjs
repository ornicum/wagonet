#!/usr/bin/env node
/*
 * Validate every mermaid block in the given markdown files with mermaid's own
 * parser, instead of guessing at the grammar with regular expressions.
 *
 * Why this exists: three separate releases shipped mermaid blocks that GitHub
 * refused to render. Each time, a hand-written heuristic guard was added for
 * the one construct that had just been reported, and each time a different
 * construct broke next (`::` in a state label, `;` in a note, unquoted `()` in
 * a flowchart node). Only the real parser can prove a diagram renders.
 *
 * Usage (from the repository root):
 *   npm install --no-save --no-package-lock mermaid jsdom
 *   node .github/scripts/validate_mermaid.cjs            # all published markdown
 *   node .github/scripts/validate_mermaid.cjs README.md  # or named files
 *
 * With no arguments every published markdown file is scanned, so a diagram
 * added later is covered automatically. `docs/tasks/` is excluded: those are
 * internal briefs and are not published.
 *
 * Exit code 0 = every block parses, 1 = at least one failure (printed with the
 * file, the block's starting line, and mermaid's own parse error).
 */

'use strict';

const fs = require('fs');

// mermaid expects a browser environment even for parse-only use.
const { JSDOM } = require('jsdom');
const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
global.window = dom.window;
global.document = dom.window.document;
Object.defineProperty(global, 'navigator', {
  value: dom.window.navigator,
  configurable: true,
});

// mermaid >= 10 is ESM-only; under require() the API hangs off `.default`.
const mermaidModule = require('mermaid');
const mermaid = mermaidModule.default || mermaidModule;
if (typeof mermaid.parse !== 'function') {
  console.error('could not resolve the mermaid parser API from the installed package');
  process.exit(2);
}
if (typeof mermaid.initialize === 'function') {
  mermaid.initialize({ startOnLoad: false, securityLevel: 'loose' });
}

/** Pull every ```mermaid block out of a markdown file. */
function extractBlocks(file) {
  const lines = fs.readFileSync(file, 'utf8').split('\n');
  const blocks = [];
  let current = null;
  lines.forEach((line, idx) => {
    const trimmed = line.trim();
    if (!current && trimmed.startsWith('```mermaid')) {
      current = { start: idx + 1, lines: [] };
      return;
    }
    if (current && trimmed.startsWith('```')) {
      blocks.push({ start: current.start, text: current.lines.join('\n') });
      current = null;
      return;
    }
    if (current) current.lines.push(line);
  });
  if (current) {
    blocks.push({ start: current.start, text: current.lines.join('\n'), unterminated: true });
  }
  return blocks;
}

/** Published markdown to scan when no files are given on the command line. */
function defaultTargets() {
  const found = [
    'README.md',
    'SECURITY.md',
    'CONTRIBUTING.md',
    'CODE_OF_CONDUCT.md',
    'TODO.md',
  ].filter((f) => fs.existsSync(f));

  // Only the top level of docs/: docs/tasks holds internal, unpublished briefs.
  if (fs.existsSync('docs')) {
    for (const entry of fs.readdirSync('docs', { withFileTypes: true })) {
      if (entry.isFile() && entry.name.endsWith('.md')) found.push(`docs/${entry.name}`);
    }
  }
  return found;
}

async function main() {
  const args = process.argv.slice(2);
  const files = args.length > 0 ? args : defaultTargets();
  if (files.length === 0) {
    console.error('no markdown files found to scan');
    return 2;
  }

  let checked = 0;
  const failures = [];

  for (const file of files) {
    if (!fs.existsSync(file)) {
      failures.push(`${file}: file not found`);
      continue;
    }
    for (const block of extractBlocks(file)) {
      checked += 1;
      if (block.unterminated) {
        failures.push(`${file}:${block.start} unterminated mermaid fence`);
        continue;
      }
      try {
        await mermaid.parse(block.text);
      } catch (err) {
        const firstLine = String(err && err.message ? err.message : err)
          .split('\n')
          .slice(0, 3)
          .join(' | ');
        failures.push(`${file}:${block.start} ${firstLine}`);
      }
    }
  }

  if (failures.length > 0) {
    console.log(`mermaid: ${checked} block(s) checked, ${failures.length} failed\n`);
    for (const f of failures) console.log(`  - ${f}`);
    return 1;
  }
  console.log(`mermaid: ${checked} block(s) checked, all parse cleanly`);
  return 0;
}

main().then(
  (code) => process.exit(code),
  (err) => {
    console.error('validator crashed:', err && err.message ? err.message : err);
    process.exit(2);
  }
);
