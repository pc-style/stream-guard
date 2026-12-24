import { defineConfig } from "blume";

const madefor = {
  name: "Madefor",
  variants: [{ src: "../public/fonts/madefor.woff2", weight: "400..800" }],
};

export default defineConfig({
  title: "PII Guard",
  description: "How to cover the private parts of your screen with PII Guard.",
  logo: { image: "/icon.svg", text: "PII Guard", href: "https://stream-guard.pcstyle.dev/" },
  content: { root: "../../docs" },
  github: { owner: "pc-style", repo: "stream-guard", dir: "docs" },
  // Nobody would get the answers.
  feedback: false,
  theme: {
    accent: "#3b5b8e",
    background: "#f7f8f9",
    // The rest of the website is light too.
    mode: "light",
    toggle: false,
    fonts: {
      display: madefor,
      body: madefor,
      mono: { name: "JetBrains Mono", variants: [{ src: "../public/fonts/jetbrains-mono.woff2", weight: "400..600" }] },
    },
  },
  deployment: { site: "https://stream-guard.pcstyle.dev", base: "/docs" },
});
