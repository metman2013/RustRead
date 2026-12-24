// Writes build-number.json, which gives a build of the app its number.
//
// Installers and Android insist on versions of three parts, so build 57 is 1.0.57
// to them. Android compares 1000057, which keeps growing with the builds.

const build = Number(process.env.RUSTREAD_BUILD);
if (!Number.isInteger(build) || build < 1) throw new Error('RUSTREAD_BUILD should be a number');
require('node:fs').writeFileSync('build-number.json', JSON.stringify({ version: `1.0.${build}` }));
