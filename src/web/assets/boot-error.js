// The boot line's safety net: this loads before app.js, so a failure of
// app.js itself — a syntax error, a throw, anything — still leaves the page
// saying something instead of going blank. It stays tiny and depends on
// nothing; the real UI code hides this line once it is up.
(function () {
  function bootLine() {
    return document.getElementById("boot");
  }
  function fail(text) {
    var line = bootLine();
    if (!line) return;
    line.textContent = text;
    line.hidden = false;
  }
  window.addEventListener("error", function (event) {
    // Resource-load errors carry no message; only script errors do.
    if (event && event.message) fail(event.message);
  });
  window.addEventListener("unhandledrejection", function () {
    fail("The page hit a script error.");
  });
})();
