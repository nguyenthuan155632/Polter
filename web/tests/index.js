// Entry point for `node --test web/tests/`: loads every *.test.mjs file in this folder.
const { readdirSync } = require('node:fs');
const { join } = require('node:path');
const { pathToFileURL } = require('node:url');

(async () => {
  for (const name of readdirSync(__dirname).filter((file) => file.endsWith('.test.mjs')).sort()) {
    await import(pathToFileURL(join(__dirname, name)).href);
  }
})();
