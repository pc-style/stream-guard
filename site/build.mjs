// Puts the website together in dist/: the files in public/, the OBS guide from docs/obs.md, and
// the app's detector as WebAssembly for the demo.
import { execFileSync } from "node:child_process";
import { cpSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { marked } from "marked";

process.chdir(import.meta.dirname);
const read = path => readFileSync(path, "utf8");

const footer = `<footer><nav class="page" aria-label="More">
 <span>PII Guard is free, open source and made by <a class="link" href="https://pcstyle.dev">pcstyle</a></span>
 <a href="/obs">OBS guide</a>
 <a href="https://github.com/pc-style/stream-guard/issues">Report a problem</a>
 <a href="/credits">Credits</a>
</nav></footer>`;

const home = read("public/index.html");
const header = home.match(/<header[^]*?<\/header>/)[0].replace('class="page"', 'class="page doc"');

function page(path, title, description, body, picture = "share-home.png", shows = home.match(/og:image:alt" content="([^"]*)"/)[1]) {
  writeFileSync(`dist/${path}.html`, `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>${title}</title>
<meta name="description" content="${description}">
<link rel="canonical" href="https://stream-guard.pcstyle.dev/${path}">
<link rel="icon" href="/favicon.ico" sizes="32x32">
<link rel="icon" href="/icon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
<meta name="theme-color" content="#f7f8f9">
<meta property="og:type" content="website">
<meta property="og:site_name" content="PII Guard">
<meta property="og:url" content="https://stream-guard.pcstyle.dev/${path}">
<meta property="og:title" content="${title}">
<meta property="og:description" content="${description}">
<meta property="og:image" content="https://stream-guard.pcstyle.dev/${picture}">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="${shows}">
<meta name="twitter:card" content="summary_large_image">
<link rel="preload" href="/fonts/madefor.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/style.css">
</head>
<body>
${header}
<main class="page doc">
${body}
</main>
${footer.replace('class="page"', 'class="page doc"')}
</body>
</html>
`);
}

// Headings get the same anchors as on GitHub, and wide tables scroll on phones.
marked.use({
  renderer: {
    heading({ tokens, depth, text }) {
      const id = text.toLowerCase().replace(/[^\w\- ]/g, "").replaceAll(" ", "-");
      return `<h${depth} id="${id}">${this.parser.parseInline(tokens)}</h${depth}>\n`;
    },
  },
  hooks: {
    postprocess: html => html.replaceAll("<table>", '<div class="wide"><table>').replaceAll("</table>", "</table></div>"),
  },
});

rmSync("dist", { recursive: true, force: true });
cpSync("public", "dist", { recursive: true });
writeFileSync("dist/index.html", home.replace("<!-- footer -->", footer));

const film = '<video class="film" controls preload="none" playsinline poster="/video/obs.jpg" src="/video/obs.mp4" aria-label="Setting up PII Guard in OBS"></video>';
page("obs", "PII Guard in OBS", "Add PII Guard to OBS, check that it covers your private text, and match your sound and camera.",
  marked.parse(read("../docs/obs.md").replace(/(\w)'(\w)/g, "$1’$2")).replace("</h1>", `</h1>\n${film}`),
  "share-obs.png", "An email address typed into a form, and OBS showing the same form with the address covered");
page("credits", "Credits | PII Guard", "Who made the pictures, icons and fonts on this website.", marked.parse(read("credits.md")));

page("404", "Page not found | PII Guard", "This page does not exist.", '<h1>There is no such page</h1>\n<p><a href="/">Go to the start page</a></p>');

execFileSync("cargo", ["build", "--release", "--locked", "--target", "wasm32-unknown-unknown"], { cwd: "detector", stdio: "inherit" });
cpSync("detector/target/wasm32-unknown-unknown/release/pii_guard_site_detector.wasm", "dist/detector.wasm");
