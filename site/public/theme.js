// Share Blume's preference so the docs and the demo open in the same theme.
(() => {
  const system = matchMedia("(prefers-color-scheme: dark)");
  const root = document.documentElement;
  const key = "blume-theme";
  let choice, unsaved = false;
  function apply() {
    const dark = choice ? choice === "dark" : system.matches;
    root.dataset.theme = dark ? "dark" : "light";
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) meta.content = dark ? "#101216" : "#f7f8f9";
  }
  function read() {
    if (unsaved) return;
    try { choice = localStorage.getItem(key); } catch { choice = root.dataset.theme; }
    apply();
  }
  read();
  system.addEventListener("change", read);
  addEventListener("pageshow", read);
  addEventListener("storage", read);
  document.addEventListener("DOMContentLoaded", () => {
    const button = document.querySelector(".theme");
    if (!button) return; // Blume handles the docs toggle.
    button.hidden = false;
    button.onclick = () => {
      choice = root.dataset.theme === "dark" ? "light" : "dark";
      apply();
      try {
        localStorage.setItem(key, choice);
        unsaved = false;
      } catch { unsaved = true; }
    };
  });
})();
