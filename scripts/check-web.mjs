// 前端静态检查：内联与外链脚本的语法、页面里引用的本地文件是否存在。
// 纯 Node 标准库，CI 和本地都能跑：node scripts/check-web.mjs
import { readdirSync, readFileSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';
import vm from 'node:vm';

const here = dirname(fileURLToPath(import.meta.url));
const pub = join(here, '..', 'public');
let failed = 0;

function checkScript(code, label) {
  try {
    new vm.Script(code);
  } catch (error) {
    failed += 1;
    console.error(`✗ ${label}: ${error.message}`);
  }
}

const files = readdirSync(pub);

for (const name of files.filter((f) => f.endsWith('.js'))) {
  checkScript(readFileSync(join(pub, name), 'utf8'), name);
}

for (const name of files.filter((f) => f.endsWith('.html'))) {
  const html = readFileSync(join(pub, name), 'utf8');

  let index = 0;
  for (const match of html.matchAll(/<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g)) {
    index += 1;
    checkScript(match[1], `${name} 内联脚本 #${index}`);
  }

  for (const match of html.matchAll(/(?:src|href)="([^"#:]+)"/g)) {
    const target = match[1];
    if (/^(https?:|\/\/|data:|mailto:)/.test(target)) continue;
    if (!existsSync(join(pub, target))) {
      failed += 1;
      console.error(`✗ ${name}: 引用了不存在的 ${target}`);
    }
  }
}

if (failed) {
  console.error(`\n共 ${failed} 个问题`);
  process.exit(1);
}

console.log(`前端检查通过：${files.filter((f) => f.endsWith('.html')).length} 个页面`);
