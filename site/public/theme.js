// Share Blume's preference so the docs and the demo open in the same theme.
(() => {
  const system = matchMedia("(prefers-color-scheme: dark)");
  const root = document.documentElement;
  const key = "blume-theme";
  let choice;
  function apply() {
    const dark = choice ? choice === "dark" : system.matches;
    root.dataset.theme = dark ? "dark" : "light";
    document.querySelector('meta[name="theme-color"]').content = dark ? "#101216" : "#f7f8f9";
  }
  function read() {
    try { choice = localStorage.getItem(key); } catch {}
    apply();
  }
  read();
  system.addEventListener("change", apply);
  addEventListener("pageshow", read);
  addEventListener("storage", read);
  document.addEventListener("DOMContentLoaded", () => {
    const button = document.querySelector(".theme");
    button.hidden = false;
    button.onclick = () => {
      choice = root.dataset.theme === "dark" ? "light" : "dark";
      apply();
      try { localStorage.setItem(key, choice); } catch {}
    };
  });
})();
