// TV remote control for unified media (Dec 2026).
//
// On a TV (Samsung Tizen, LG webOS, or any browser opened once with ?tv=1) the remote's arrow keys
// move a visible highlight to the nearest thing on screen in that direction, OK presses it, and
// Back closes a pop-up or goes back a page (on the home page, inside the TV app, it exits).
//
// In the player, with no control highlighted: OK = play/pause, Right = forward 30 s, Left = back 10 s
// (the player's own shortcuts), Up/Down = show the controls and highlight one. Back then returns
// to plain watching, and Back again leaves the player. While the Skip Intro button is up, OK presses
// it instead (the play/pause key still pauses). The remote's play, pause, rewind,
// fast-forward and stop keys work there too.
//
// Off everywhere else: a computer or phone never runs any of this unless ?tv=1 was opened on it
// (?tv=0 turns it off again).
(function () {
  "use strict";
  // The page's first script (TV_MARK in app.rs) decides whether this is a TV.
  if (!document.documentElement.classList.contains("tv-mode")) return;

  var inTizenApp = typeof window.tizen !== "undefined";

  // A highlight that reads from across the room.
  var style = document.createElement("style");
  style.textContent =
    ".tv-mode :focus{outline:none}" +
    // Drawn just inside the edge, so a scrolling row of posters cannot cut it off.
    ".tv-mode .tv-focus{outline:4px solid #60a5fa !important;outline-offset:-4px;border-radius:8px;" +
    "box-shadow:0 0 0 8px rgba(96,165,250,.35) !important;position:relative;z-index:5}" +
    ".tv-mode .tv-ok{outline:4px solid #60a5fa;outline-offset:3px}" +
    ".tv-mode{scroll-behavior:smooth}";
  (document.head || document.documentElement).appendChild(style);

  var KEY = {
    37: "left", 38: "up", 39: "right", 40: "down", 13: "ok",
    10009: "back", 8: "back", 27: "back", 461: "back", // Tizen, browser, webOS Back
    10252: "playpause", 415: "play", 19: "pause", 413: "stop", 412: "rewind", 417: "forward",
  };
  var NAMED = {
    ArrowLeft: "left", ArrowUp: "up", ArrowRight: "right", ArrowDown: "down", Enter: "ok",
    XF86Back: "back", GoBack: "back", BrowserBack: "back", Escape: "back", Backspace: "back",
    MediaPlayPause: "playpause", MediaPlay: "play", MediaPause: "pause", MediaStop: "stop",
    MediaRewind: "rewind", MediaFastForward: "forward",
  };

  var FOCUSABLE =
    'a[href],button,input:not([type=hidden]),select,textarea,[tabindex]:not([tabindex="-1"]),' +
    '[role=button],[role=link],[role=tab],[role=menuitem],[role=option],[role=checkbox],[role=switch],' +
    'summary,[class*="cursor-pointer"],video[controls]';

  var current = null; // the highlighted element
  var synthetic = false; // set while this script sends a key to the page itself

  function visible(el) {
    if (el.disabled || el.getAttribute("aria-hidden") === "true") return false;
    var r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) return false;
    var s = getComputedStyle(el);
    if (s.visibility === "hidden" || s.display === "none" || +s.opacity === 0) return false;
    if (s.pointerEvents === "none") return false;
    return true;
  }

  // The topmost open pop-up, if any: navigation stays inside it.
  function openDialog() {
    var all = document.querySelectorAll('[role=dialog],[aria-modal=true],[data-tv-box],.fixed.inset-0.z-50');
    for (var i = all.length - 1; i >= 0; i--) {
      if (visible(all[i]) && !all[i].querySelector("video")) return all[i];
    }
    return null;
  }

  // An open drop-down panel (the Log In box, the theme picker, the player's subtitle and audio
  // menus): a floating box next to the button that opened it. Up/Down move inside it; moving off
  // it, or Back, closes it.
  function openPanel() {
    var all = document.querySelectorAll(".absolute.z-50, .absolute.z-40:not(.inset-0)");
    for (var i = all.length - 1; i >= 0; i--) {
      var p = all[i];
      if (visible(p) && p.querySelector(FOCUSABLE)) return p;
    }
    return null;
  }

  // The button that opened a panel: the button beside it in the same wrapper.
  function panelToggle(panel) {
    var wrap = panel.parentElement;
    if (!wrap) return null;
    for (var i = 0; i < wrap.children.length; i++) {
      var c = wrap.children[i];
      if (c !== panel && c.matches(FOCUSABLE)) return c;
    }
    return null;
  }

  function candidates() {
    var root = openDialog() || openPanel() || document;
    var list = root.querySelectorAll(FOCUSABLE);
    var out = [];
    for (var i = 0; i < list.length; i++) {
      var el = list[i];
      if (!visible(el)) continue;
      // Skip an element whose clickable ancestor is already a candidate (a card and its inner div).
      var p = el.parentElement, nested = false;
      while (p && p !== root) {
        if (p.matches && p.matches(FOCUSABLE) && visible(p) && p.tagName !== "LABEL") { nested = true; break; }
        p = p.parentElement;
      }
      if (!nested) out.push(el);
    }
    return out;
  }

  function highlight(el) {
    if (current && current !== el) current.classList.remove("tv-focus");
    current = el;
    if (!el) return;
    if (!el.hasAttribute("tabindex") && !/^(A|BUTTON|INPUT|SELECT|TEXTAREA|SUMMARY)$/.test(el.tagName)) {
      el.setAttribute("tabindex", "-1");
    }
    el.classList.add("tv-focus");
    try { el.focus({ preventScroll: true }); } catch (e) { el.focus(); }
    el.scrollIntoView({ block: "center", inline: "nearest", behavior: "smooth" });
    if (inPlayer()) wakeControls();
  }

  function centre(r) { return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }

  // Nearest candidate in a direction: the gap along the direction plus a heavier penalty for the
  // gap off to the side (edge to edge, so a poster a little lower than a menu item still counts as
  // beside it). Something must start past the current item's far edge to count as "that way".
  function nearest(dir) {
    var list = candidates();
    if (!current || !document.contains(current) || !visible(current)) return firstOnScreen(list);
    var a = current.getBoundingClientRect(), ca = centre(a);
    // The side menu opens over the page while it is used: what it covers is still to its right.
    var page = current.closest("aside") && document.querySelector("main");
    if (page) a = { left: a.left, top: a.top, bottom: a.bottom, right: Math.min(a.right, page.getBoundingClientRect().left) };
    var best = null, bestScore = Infinity;
    for (var i = 0; i < list.length; i++) {
      var el = list[i];
      if (el === current || current.contains(el) || el.contains(current)) continue;
      // Up and Down stay in the side menu, or out of it; Left and Right go between the two.
      if ((dir === "up" || dir === "down") && !el.closest("aside") !== !current.closest("aside")) continue;
      var b = el.getBoundingClientRect(), cb = centre(b);
      var main, gap, offset;
      if (dir === "left" || dir === "right") {
        main = dir === "right" ? b.left - a.right : a.left - b.right;
        if (main < -8) continue;
        gap = Math.max(b.top - a.bottom, a.top - b.bottom, 0);
        offset = Math.abs(cb.y - ca.y);
      } else {
        main = dir === "down" ? b.top - a.bottom : a.top - b.bottom;
        if ((dir === "down" ? cb.y - ca.y : ca.y - cb.y) <= 1) continue;
        gap = Math.max(b.left - a.right, a.left - b.right, 0);
        offset = Math.abs(cb.x - ca.x);
      }
      main = Math.max(main, 0);
      // Up/Down: only within the cone in that direction. Left/Right always reach across (from the
      // side menu into the page however far it has scrolled).
      if ((dir === "up" || dir === "down") && gap > main * 2 + 120) continue;
      var score = main + gap * 2 + offset * 0.1;
      if (score < bestScore) { bestScore = score; best = el; }
    }
    return best;
  }

  function firstOnScreen(list) {
    // A page can say where to start: the home page's Resume button.
    for (var k = 0; k < list.length; k++) if (list[k].hasAttribute("data-tv-first")) return list[k];
    var vh = window.innerHeight, best = null, bestScore = Infinity;
    for (var i = 0; i < list.length; i++) {
      var r = list[i].getBoundingClientRect();
      if (r.bottom < 0 || r.top > vh) continue;
      var score = r.top * 2 + r.left;
      if (score < bestScore) { bestScore = score; best = list[i]; }
    }
    return best || list[0] || null;
  }

  function move(dir) {
    var next = nearest(dir);
    if (next) { highlight(next); return; }
    // Nothing more that way inside an open menu: close it and carry on from its button.
    var panel = openPanel();
    if (panel) {
      var toggle = panelToggle(panel);
      if (toggle) {
        toggle.click();
        highlight(toggle);
        setTimeout(function () { var n = nearest(dir); if (n) highlight(n); }, 100);
      }
      return;
    }
    // Nothing further that way on screen: scroll so more comes into view.
    if (dir === "down") window.scrollBy(0, window.innerHeight * 0.6);
    if (dir === "up") window.scrollBy(0, -window.innerHeight * 0.6);
  }

  // ── Player ────────────────────────────────────────────────────────────────────────────────
  function video() { return document.querySelector("video"); }
  function inPlayer() { var v = video(); return !!(v && visible(v) && v.closest(".fixed.inset-0")); }
  function wakeControls() {
    var v = video();
    var box = v && v.closest(".fixed.inset-0");
    if (box) box.dispatchEvent(new MouseEvent("mousemove", { bubbles: true }));
  }
  // Hand a key to the player's own shortcuts (k = play/pause, j/l = 10 s back/forward).
  function playerKey(key, shift) {
    synthetic = true;
    try { window.dispatchEvent(new KeyboardEvent("keydown", { key: key, shiftKey: !!shift, bubbles: true, cancelable: true })); }
    finally { synthetic = false; }
    wakeControls();
  }
  // The Skip Intro button, when OK would press it: the video is playing and no control is highlighted.
  function skipIntro() {
    var b = document.querySelector("[data-skip-intro]"), v = video();
    if (!b || !visible(b) || !v || v.paused) return null;
    return current && document.contains(current) && visible(current) ? null : b;
  }
  function leavePlayer() {
    var b = document.querySelector('button[aria-label="Go back"]');
    if (b) b.click(); else history.back();
  }

  function back() {
    var dlg = openDialog();
    // The player's own questions (resume, cannot play) have no close button: Back leaves.
    if (dlg && inPlayer() && !dlg.querySelector('[aria-label*="lose" i]')) { leavePlayer(); return; }
    if (dlg) {
      // The app's pop-ups close on Escape.
      synthetic = true;
      try {
        (dlg.contains(document.activeElement) ? document.activeElement : dlg)
          .dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
      } finally { synthetic = false; }
      setTimeout(function () { if (openDialog() === dlg) { var c = dlg.querySelector('[aria-label*="lose" i]') || dlg.querySelector("button"); if (c) c.click(); } }, 150);
      highlight(null);
      return;
    }
    var panel = openPanel();
    if (panel) {
      var toggle = panelToggle(panel);
      if (toggle) { toggle.click(); highlight(toggle); }
      return;
    }
    if (inPlayer()) {
      if (current && document.contains(current) && visible(current)) { current.classList.remove("tv-focus"); current.blur(); current = null; return; }
      leavePlayer();
      return;
    }
    if (location.pathname === "/" && inTizenApp) {
      try { tizen.application.getCurrentApplication().exit(); } catch (e) {}
      return;
    }
    history.back();
  }

  function typing(el) {
    return el && (el.tagName === "TEXTAREA" || (el.tagName === "INPUT" && !/^(checkbox|radio|button|submit|range|color|file)$/i.test(el.type)));
  }

  window.addEventListener("keydown", function (e) {
    if (synthetic) return;
    var action = KEY[e.keyCode] || NAMED[e.key];
    if (!action) return;
    var active = document.activeElement;

    // While typing, Left/Right/Backspace edit the text; Up/Down/OK/Back still leave the box.
    if (typing(active)) {
      if (e.key === "Backspace" || action === "left" || action === "right") return;
      if (action === "ok") return; // opens the TV keyboard / submits
      if (e.key === "Escape" || e.keyCode === 10009 || e.keyCode === 461) { active.blur(); e.preventDefault(); e.stopImmediatePropagation(); return; }
    }

    if (inPlayer()) {
      var controlHighlighted = current && document.contains(current) && visible(current);
      // With a box open over the video, the arrows and OK are for the box, not what is behind it.
      var box = openDialog();
      if (box && !(controlHighlighted && box.contains(current)) && /^(left|right|up|down|ok)$/.test(action)) {
        highlight(firstOnScreen(candidates()));
        e.preventDefault();
        e.stopImmediatePropagation();
        return;
      }
      var v = video();
      switch (action) {
        case "playpause": playerKey("k"); break;
        case "play": if (v && v.paused) playerKey("k"); else wakeControls(); break;
        case "pause": if (v && !v.paused) playerKey("k"); else wakeControls(); break;
        case "rewind": playerKey("j"); break;
        case "forward": playerKey("l"); break;
        case "stop": leavePlayer(); break;
        case "back": back(); break;
        case "ok":
          // A focused button answers OK itself; the play button lets go of the focus when pressed.
          if (controlHighlighted) { if (/^(A|BUTTON|SELECT)$/.test(current.tagName) && active === current) return; current.click(); }
          else if (skipIntro()) skipIntro().click();
          else playerKey("k");
          break;
        case "left": case "right":
          // A slider moves; Up and Down leave it. The seek bar goes by the player's own 10 seconds:
          // its half-second step would take all evening.
          if (controlHighlighted && current.getAttribute("aria-label") === "Seek") playerKey(action === "right" ? "ArrowRight" : "ArrowLeft");
          else if (controlHighlighted && current.type === "range") {
            if (action === "right") current.stepUp(); else current.stepDown();
            current.dispatchEvent(new Event("input", { bubbles: true }));
            wakeControls();
          }
          else if (controlHighlighted) move(action);
          // Right skips 30 s ahead (the player's Shift+Right), Left goes back 10 s.
          else if (action === "right") playerKey("ArrowRight", true);
          else { wakeControls(); return; } // the player's own 10-second step back
          break;
        case "up": case "down":
          wakeControls();
          // Nothing is below the volume slider: Down goes to the button beside it.
          if (controlHighlighted && current.type === "range" && !box && !nearest(action)) move("left");
          else if (controlHighlighted) move(action);
          else setTimeout(function () { highlight(firstPlayerControl()); }, 50);
          break;
      }
      e.preventDefault();
      e.stopImmediatePropagation();
      return;
    }

    switch (action) {
      case "left": case "right": case "up": case "down": move(action); break;
      case "ok":
        if (!current || !document.contains(current)) { highlight(firstOnScreen(candidates())); break; }
        // A button that opens a drop-down panel: move the highlight into it once it shows.
        if (current.tagName === "BUTTON" && !openPanel()) {
          var opener = current;
          setTimeout(function () {
            var panel = openPanel();
            if (panel && panelToggle(panel) === opener) {
              highlight(panel.querySelector("input:not([type=hidden]),select,textarea") || firstOnScreen(candidates()));
            }
          }, 150);
        }
        // Links and buttons already answer Enter themselves; everything else gets a click.
        if (/^(A|BUTTON|SUMMARY|SELECT|TEXTAREA)$/.test(current.tagName) || typing(current)) return;
        current.click();
        break;
      case "back": back(); break;
      default: return; // media keys outside the player do nothing
    }
    e.preventDefault();
    e.stopImmediatePropagation();
  }, true);

  // The middle of the bottom control bar (play/pause), or else the first control showing.
  function firstPlayerControl() {
    var list = candidates().filter(function (el) { return el.tagName !== "VIDEO"; });
    var vh = window.innerHeight, best = null, bestScore = Infinity;
    for (var i = 0; i < list.length; i++) {
      var r = list[i].getBoundingClientRect();
      var score = Math.abs(vh - r.bottom) + Math.abs(window.innerWidth / 2 - (r.left + r.width / 2)) * 0.2;
      if (score < bestScore) { bestScore = score; best = list[i]; }
    }
    return best;
  }

  // The corner buttons lie over the page, so they are only there at its top.
  function atTop() {
    var page = document.querySelector("main");
    document.documentElement.classList.toggle("tv-scrolled", !!page && page.scrollTop > 40);
  }
  document.addEventListener("scroll", atTop, { capture: true, passive: true });

  // A page change (the app swaps pages without reloading) drops the old highlight.
  var lastPath = location.pathname;
  setInterval(function () {
    if (location.pathname !== lastPath) {
      lastPath = location.pathname;
      atTop();
      if (current) current.classList.remove("tv-focus");
      current = null;
    } else if (current && !document.contains(current)) {
      current = null;
    }
    // Show which button OK presses.
    var skip = document.querySelector("[data-skip-intro]");
    if (skip) skip.classList.toggle("tv-ok", skipIntro() === skip);
  }, 300);

  // Inside the Samsung app, ask the TV to send the media keys to the page too.
  if (inTizenApp && tizen.tvinputdevice) {
    ["MediaPlayPause", "MediaPlay", "MediaPause", "MediaStop", "MediaRewind", "MediaFastForward"].forEach(function (k) {
      try { tizen.tvinputdevice.registerKey(k); } catch (e) {}
    });
  }
})();
