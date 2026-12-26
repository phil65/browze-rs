// Prepares the npm packages for publishing, after `napi create-npm-dirs` and `napi artifacts`:
// - npm refuses new packages with "win32" in the name as spam, so the Windows package has another
//   name than napi gives it (also in the loader, index.js)
// - index.js checks for the current version
// - package.json lists the platform packages as optional dependencies
import fs from "node:fs";
import path from "node:path";

const RENAMED = { "browze-rs-win32-x64-msvc": "browze-rs-windows-x64-msvc" };

const read = (file) => JSON.parse(fs.readFileSync(file, "utf8"));
const write = (file, data) => fs.writeFileSync(file, `${JSON.stringify(data, null, 2)}\n`);

const root = read("package.json");
let loader = fs.readFileSync("index.js", "utf8");
root.optionalDependencies = {};
for (const entry of fs.readdirSync("npm").sort()) {
  const file = path.join("npm", entry, "package.json");
  const pkg = read(file);
  const name = RENAMED[pkg.name] ?? pkg.name;
  if (name !== pkg.name) {
    loader = loader.replaceAll(`'${pkg.name}`, `'${name}`);
    const readme = path.join("npm", entry, "README.md");
    fs.writeFileSync(readme, fs.readFileSync(readme, "utf8").replaceAll(pkg.name, name));
  }
  if (!loader.includes(`require('${name}')`)) throw new Error(`index.js doesn't load ${name}`);
  if (pkg.version !== root.version) throw new Error(`${name} is ${pkg.version}, not ${root.version}`);
  write(file, { ...pkg, name, repository: pkg.repository ?? root.repository });
  root.optionalDependencies[name] = pkg.version;
}
loader = loader
  .replace(/(bindingPackageVersion\) !== )'[^']+'/g, `$1'${root.version}'`)
  .replace(/(version mismatch, expected )\S+/g, `$1${root.version}`);
if (!loader.includes(`!== '${root.version}'`)) throw new Error("no version check in index.js");
fs.writeFileSync("index.js", loader);
write("package.json", root);
console.log("optionalDependencies:", root.optionalDependencies);
