// 把 `evuios` 上有什么、各要什么参数、会用到哪些接口，写进 dist/surface.json。
// `evpkg check` 用它核对应用的代码，所以这里不手写任何名字。
import ts from 'typescript';
import { writeFileSync } from 'node:fs';

const options = ts.parseJsonConfigFileContent(ts.readConfigFile('tsconfig.json', ts.sys.readFile).config, ts.sys, '.').options;
const program = ts.createProgram(['src/index.ts'], options);
const checker = program.getTypeChecker();
const source = program.getSourceFile('src/index.ts');
const ours = (node) => !node.getSourceFile().isDeclarationFile;

const create = source.statements.find((s) => ts.isFunctionDeclaration(s) && s.name?.text === 'create');
const root = create.body.statements.find(ts.isReturnStatement).expression;

/** 一段代码直接或间接用到的接口和事件。间接看不出来的，在源码里写 `@uses 接口名`。 */
function uses(node, found, seen) {
  if (seen.has(node)) return;
  seen.add(node);
  for (const tag of ts.getJSDocTags(node)) if (tag.tagName.text === 'uses') found.calls.add(ts.getTextOfJSDocComment(tag.comment).trim());
  const visit = (n) => {
    if (ts.isCallExpression(n) && ts.isIdentifier(n.expression) && n.arguments[0] && ts.isStringLiteral(n.arguments[0])) {
      if (n.expression.text === 'call') found.calls.add(n.arguments[0].text);
      if (n.expression.text === 'on') found.events.add(n.arguments[0].text);
    }
    if (ts.isIdentifier(n) && !ts.isPropertyAccessExpression(n.parent)) follow(n, found, seen);
    ts.forEachChild(n, visit);
  };
  visit(node);
}

function follow(id, found, seen) {
  let symbol = ts.isShorthandPropertyAssignment(id.parent) ? checker.getShorthandAssignmentValueSymbol(id.parent) : checker.getSymbolAtLocation(id);
  if (symbol && symbol.flags & ts.SymbolFlags.Alias) symbol = checker.getAliasedSymbol(symbol);
  const from = symbol?.valueDeclaration;
  if (!from || !ours(from) || (from.getSourceFile() === source && from.pos >= root.pos && from.end <= root.end)) return;
  // `call`、`on` 自己不算，它们的第一个参数才说明用了什么。
  const top = ts.isFunctionDeclaration(from) || (ts.isVariableDeclaration(from) && from.initializer && ts.isArrowFunction(from.initializer));
  if (top && !['call', 'on', 'connect'].includes(symbol.name)) uses(from, found, seen);
}

const FLAGS = ts.TypeFormatFlags.NoTruncation | ts.TypeFormatFlags.UseSingleQuotesForStringLiteralType;
const out = {};
function walk(object, prefix) {
  for (const p of object.properties) {
    const path = prefix + p.name.text;
    const value = ts.isPropertyAssignment(p) ? p.initializer : p;
    if (ts.isPropertyAssignment(p) && ts.isObjectLiteralExpression(value)) {
      walk(value, `${path}.`);
      continue;
    }
    const symbol = checker.getSymbolAtLocation(p.name);
    const type = checker.getTypeOfSymbolAtLocation(symbol, p);
    const [signature] = type.getCallSignatures();
    const entry = {};
    if (signature) {
      entry.args = signature.parameters.map((a) => {
        const d = a.valueDeclaration;
        const text = checker.typeToString(checker.getTypeOfSymbolAtLocation(a, d), d, FLAGS);
        return { name: ts.isIdentifier(d.name) ? d.name.text : 'options', optional: checker.isOptionalParameter(d), ...(d.dotDotDotToken && { rest: true }), type: text };
      });
    }
    const found = { calls: new Set(), events: new Set() };
    uses(p, found, new Set());
    if (ts.isPropertyAssignment(p) && ts.isIdentifier(value)) follow(value, found, new Set());
    if (ts.isShorthandPropertyAssignment(p)) follow(p.name, found, new Set());
    if (found.calls.size) entry.calls = [...found.calls].sort();
    if (found.events.size) entry.events = [...found.events].sort();
    out[path] = entry;
  }
}
walk(root, '');
writeFileSync('dist/surface.json', `{\n${Object.entries(out).map(([k, v]) => `  ${JSON.stringify(k)}: ${JSON.stringify(v)}`).join(',\n')}\n}\n`);
