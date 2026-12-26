// The Android app plays files with its own player (NativeVideo.kt in um-native), which has the
// sound and picture formats a web page lacks. This makes that player answer for the page's <video>:
// player.rs marks the element, and from then on its play(), currentTime, events and the rest are the
// app's player, whose picture is behind the page. Does nothing in a browser or an older app.
(function () {
  "use strict";
  var shell = window.UnifiedShell;
  if (!shell || !shell.nativeOpen) return;
  var root = document.documentElement;
  var media = HTMLMediaElement.prototype;
  var cur = null; // the element the app's player is answering for
  // A page that was reloaded, or left for another, may have left the player running.
  shell.nativeClose();

  var style = document.createElement("style");
  style.textContent =
    // Everything but the player's own box is hidden, so the picture behind shows through.
    "html.native-on,html.native-on body{background:transparent !important}" +
    "html.native-on body{visibility:hidden}" +
    "html.native-on .native-box{visibility:visible;background:transparent !important}" +
    "html.native-on video::-webkit-media-text-track-container{display:none !important}" +
    ".native-cues{position:fixed;left:0;right:0;bottom:7%;visibility:visible;pointer-events:none;" +
    "text-align:center;color:#fff;font:500 min(4.6vh,2.85vw)/1.35 sans-serif;padding:0 2%;z-index:60}" +
    ".native-cues.top{bottom:auto;top:7%}" +
    ".native-cues>div>span{white-space:pre-line;padding:.05em .3em;-webkit-box-decoration-break:clone;" +
    "box-decoration-break:clone}";
  document.head.appendChild(style);

  // --- full screen: the page's own would be drawn over the picture, so the app hides its bars ---
  var full = false;
  function setFull(on) {
    if (full !== on) {
      full = on;
      document.dispatchEvent(new Event("fullscreenchange", { bubbles: true }));
    }
    return Promise.resolve();
  }
  Object.defineProperty(document, "fullscreenElement", { configurable: true, get: function () { return full ? root : null; } });
  root.requestFullscreen = function () { return setFull(true); };
  document.exitFullscreen = function () { return setFull(false); };

  function real(name) {
    return Object.getOwnPropertyDescriptor(media, name) ||
      Object.getOwnPropertyDescriptor(HTMLVideoElement.prototype, name);
  }
  function fire(el, name) { el.dispatchEvent(new Event(name)); }

  function now(s) {
    if (!s.playing) return s.time;
    return Math.min(s.time + ((performance.now() - s.at) / 1000) * s.rate, s.duration || Infinity);
  }

  // --- subtitles: the page has the text, but no picture of its own to draw it on ---
  function paint(s) {
    var t = now(s), low = [], high = [];
    var tracks = s.el.textTracks;
    for (var i = 0; i < tracks.length; i++) {
      if (tracks[i].mode !== "showing" || !tracks[i].cues) continue;
      for (var c = 0; c < tracks[i].cues.length; c++) {
        var cue = tracks[i].cues[c];
        if (cue.startTime > t || cue.endTime <= t) continue;
        var up = typeof cue.line === "number" && cue.line >= 0 && (cue.snapToLines ? cue.line < 5 : cue.line < 40);
        (up ? high : low).push(cue);
      }
    }
    draw(s, 0, low);
    draw(s, 1, high);
  }
  function draw(s, n, cues) {
    var key = cues.map(function (c) { return c.startTime + c.text; }).join("\n");
    if (s.shown[n] === key) return;
    s.shown[n] = key;
    var box = s.cues[n];
    box.textContent = "";
    cues.forEach(function (c) {
      var line = document.createElement("div"), text = document.createElement("span");
      text.appendChild(c.getCueAsHTML());
      // The viewer's subtitle size and colours, which the page writes as a ::cue rule.
      var sheet = s.el.parentElement && s.el.parentElement.querySelector("style");
      var rule = sheet && /::cue\s*\{([^}]*)\}/.exec(sheet.textContent);
      if (rule) text.style.cssText = rule[1];
      line.appendChild(text);
      box.appendChild(line);
    });
  }

  // --- picture tools: the page's CSS, as numbers the app's player can use ---
  // Each is a 3x4 colour matrix: what red, green and blue become, and what is added (0 to 1).
  function grey(r, g, b, n) { // n: how much of the colour is left
    var k = 1 - n;
    return [r * k + n, g * k, b * k, 0, r * k, g * k + n, b * k, 0, r * k, g * k, b * k + n, 0];
  }
  var paints = {
    brightness: function (n) { return [n, 0, 0, 0, 0, n, 0, 0, 0, 0, n, 0]; },
    contrast: function (n) { var o = (1 - n) / 2; return [n, 0, 0, o, 0, n, 0, o, 0, 0, n, o]; },
    invert: function (n) { var k = 1 - 2 * n; return [k, 0, 0, n, 0, k, 0, n, 0, 0, k, n]; },
    saturate: function (n) { return grey(0.213, 0.715, 0.072, n); },
    grayscale: function (n) { return grey(0.2126, 0.7152, 0.0722, 1 - Math.min(n, 1)); },
    sepia: function (n) {
      var k = 1 - Math.min(n, 1);
      return [0.393 + 0.607 * k, 0.769 * (1 - k), 0.189 * (1 - k), 0,
        0.349 * (1 - k), 0.686 + 0.314 * k, 0.168 * (1 - k), 0,
        0.272 * (1 - k), 0.534 * (1 - k), 0.131 + 0.869 * k, 0];
    },
    "hue-rotate": function (a) {
      var c = Math.cos(a), s = Math.sin(a);
      return [0.213 + c * 0.787 - s * 0.213, 0.715 - c * 0.715 - s * 0.715, 0.072 - c * 0.072 + s * 0.928, 0,
        0.213 - c * 0.213 + s * 0.143, 0.715 + c * 0.285 + s * 0.14, 0.072 - c * 0.072 - s * 0.283, 0,
        0.213 - c * 0.213 - s * 0.787, 0.715 - c * 0.715 + s * 0.715, 0.072 + c * 0.928 + s * 0.072, 0];
    }
  };
  function after(a, b) { // first b, then a
    var out = [];
    for (var r = 0; r < 3; r++) for (var c = 0; c < 4; c++) {
      out.push(a[r * 4] * b[c] + a[r * 4 + 1] * b[4 + c] + a[r * 4 + 2] * b[8 + c] + (c === 3 ? a[r * 4 + 3] : 0));
    }
    return out;
  }
  function look(css) {
    var out = {}, m = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0], same = m.join();
    var part, parts = /([a-z-]+)\(([-\d.e]+)(%|deg|px)?\)/g;
    while ((part = parts.exec(css.filter))) {
      var n = parseFloat(part[2]);
      if (part[3] === "%") n /= 100;
      if (part[3] === "deg") n *= Math.PI / 180;
      if (part[1] === "blur") out.blur = n;
      else if (paints[part[1]]) m = after(paints[part[1]](n), m);
    }
    m = m.map(function (x) { return Math.round(x * 1e5) / 1e5; });
    if (m.join() !== same) {
      out.matrix = [m[0], m[1], m[2], 0, m[3] * 255, m[4], m[5], m[6], 0, m[7] * 255,
        m[8], m[9], m[10], 0, m[11] * 255, 0, 0, 0, 1, 0];
    }
    var t = /^matrix\(([^)]*)\)/.exec(css.transform);
    if (t) {
      t = t[1].split(",").map(Number);
      var wide = Math.hypot(t[0], t[1]);
      out.rotate = Math.atan2(t[1], t[0]) * 180 / Math.PI;
      out.scaleX = wide;
      out.scaleY = wide && (t[0] * t[3] - t[1] * t[2]) / wide;
    }
    var side = css.objectPosition.split(" ").map(function (p) { return Math.sign(parseFloat(p) - 50); });
    out.x = side[0] || 0; out.y = side[1] || 0;
    return JSON.stringify(out);
  }
  var plain = '{"x":0,"y":0}';

  // --- sound tools: player_tools.rs says what is set, before and while something plays ---
  var sound = "";
  window.umNativeSound = function (json) {
    if (json === sound) return;
    sound = json;
    if (cur && shell.nativeSound) shell.nativeSound(json);
  };

  function close(s) {
    if (cur !== s) return;
    cur = null;
    clearInterval(s.timer);
    s.cues.forEach(function (b) { b.remove(); });
    s.box.classList.remove("native-box");
    root.classList.remove("native-on");
    shell.nativeClose();
  }

  function open(s, url) {
    if (cur) close(cur);
    cur = s;
    s.time = 0; s.at = performance.now(); s.duration = NaN; s.playing = false; s.ready = 0;
    s.want = false; s.ended = false; s.error = null; s.size = [0, 0]; s.buffered = 0; s.fit = "";
    s.look = plain;
    s.shown = ["", ""];
    s.box = s.el;
    while (s.box.parentElement && s.box.parentElement !== document.body &&
           !s.box.classList.contains("fixed")) s.box = s.box.parentElement;
    s.box.classList.add("native-box");
    root.classList.add("native-on");
    s.cues = [0, 1].map(function (n) {
      var b = document.createElement("div");
      b.className = "native-cues" + (n ? " top" : "");
      document.body.appendChild(b);
      return b;
    });
    s.timer = setInterval(function () {
      if (!s.el.isConnected) return close(s);
      paint(s);
      var css = getComputedStyle(s.el), fit = css.objectFit, seen = shell.nativeLook ? look(css) : plain;
      if (fit !== s.fit) { s.fit = fit; shell.nativeFit(fit); }
      if (seen !== s.look) { s.look = seen; shell.nativeLook(seen); }
    }, 100);
    shell.nativeOpen(url, s.track);
    if (sound && shell.nativeSound) shell.nativeSound(sound);
    shell.nativeVolume(s.el.muted ? 0 : s.el.volume);
    s.rate = s.el.defaultPlaybackRate || 1;
    shell.nativeRate(s.rate);
  }

  // What the app's player reports: {t, d, w, h, b, state, playing, want, ended, error}
  window.umNativeEvent = function (m) {
    var s = cur;
    if (!s) return;
    var el = s.el, was = { playing: s.playing, ready: s.ready, ended: s.ended };
    // A report sent before the last jump would put the time back.
    if (m.seq >= s.seq) { s.time = m.t; s.at = performance.now(); }
    s.buffered = m.b; s.playing = m.playing; s.ended = m.ended;
    if (m.w && (s.size[0] !== m.w || s.size[1] !== m.h)) s.size = [m.w, m.h];
    if (m.error) {
      s.error = { code: 3, message: m.error };
      return fire(el, "error");
    }
    if (m.d > 0 && !(s.duration > 0)) {
      s.duration = m.d; s.ready = 1;
      fire(el, "durationchange");
      fire(el, "loadedmetadata");
      if (cur !== s) return;
    }
    if (m.state === 3 && s.ready < 4) { s.ready = 4; fire(el, "canplay"); }
    if (m.state === 2 && s.ready === 4) { s.ready = 2; fire(el, "waiting"); }
    if (m.playing && !was.playing) fire(el, "playing");
    // Paused by the phone itself: a call, unplugged headphones, leaving the app.
    if (!m.want && s.want && !m.ended && m.seq >= s.seq) { s.want = false; fire(el, "pause"); }
    if (m.ended && !was.ended) { s.want = false; fire(el, "pause"); fire(el, "ended"); }
    fire(el, "timeupdate");
  };

  function answer(s, name, get, set) {
    var own = real(name);
    Object.defineProperty(s.el, name, {
      configurable: true,
      get: function () { return cur === s ? get() : own.get.call(s.el); },
      set: own.set || set ? function (v) {
        if (own.set) own.set.call(s.el, v);
        if (cur === s && set) set(v);
      } : undefined,
    });
  }

  // Called by the player before it gives the element an address: `track` is the sound track to
  // play with the app's player, or -1 for the page's own.
  window.umNativeMark = function (el, track) {
    var s = el.umNative;
    if (s) { s.track = track; return; }
    s = el.umNative = { el: el, track: track, seq: 0 };
    // Late events from what the page was playing are not about what is on now.
    ["pause", "play", "playing", "waiting", "timeupdate", "canplay", "loadedmetadata", "durationchange",
     "ended", "error", "ratechange"].forEach(function (name) {
      el.addEventListener(name, function (e) {
        if (cur === s && e.isTrusted) e.stopImmediatePropagation();
      }, true);
    });
    // The page's own setter would start loading nothing, or complain about it.
    var src = real("src");
    Object.defineProperty(el, "src", {
      configurable: true,
      get: function () { return src.get.call(el); },
      set: function (url) {
        if (s.track >= 0 && String(url).indexOf("/api/media/stream/") === 0) {
          // What the page itself was playing stops, or it would go on underneath.
          el.removeAttribute("src");
          media.load.call(el);
          open(s, url);
        } else {
          close(s);
          src.set.call(el, url);
        }
      },
    });
    var time = real("currentTime");
    Object.defineProperty(el, "currentTime", {
      configurable: true,
      get: function () { return cur === s ? now(s) : time.get.call(el); },
      set: function (t) {
        if (cur !== s) return time.set.call(el, t);
        s.time = Math.max(0, t); s.at = performance.now(); s.ended = false;
        shell.nativeSeek(s.time, ++s.seq);
      },
    });
    answer(s, "duration", function () { return s.duration; });
    answer(s, "paused", function () { return !s.want; });
    answer(s, "ended", function () { return s.ended; });
    answer(s, "readyState", function () { return s.ready; });
    answer(s, "error", function () { return s.error; });
    answer(s, "videoWidth", function () { return s.size[0]; });
    answer(s, "videoHeight", function () { return s.size[1]; });
    answer(s, "buffered", function () {
      return { length: s.buffered > 0 ? 1 : 0, start: function () { return 0; }, end: function () { return s.buffered; } };
    });
    answer(s, "playbackRate", function () { return s.rate; }, function (r) {
      s.time = now(s); s.at = performance.now(); s.rate = r;
      shell.nativeRate(r);
      fire(el, "ratechange");
    });
    answer(s, "volume", function () { return real("volume").get.call(el); }, function () {
      shell.nativeVolume(el.muted ? 0 : el.volume);
    });
    answer(s, "muted", function () { return real("muted").get.call(el); }, function () {
      shell.nativeVolume(el.muted ? 0 : el.volume);
    });
    el.play = function () {
      if (cur !== s) return media.play.call(el);
      if (!s.want) { s.want = true; shell.nativePlay(++s.seq); fire(el, "play"); }
      return Promise.resolve();
    };
    el.pause = function () {
      if (cur !== s) return media.pause.call(el);
      if (s.want) {
        s.time = now(s); s.playing = false; s.want = false; ++s.seq;
        shell.nativePause(s.seq); fire(el, "pause");
      }
    };
    el.load = function () { if (cur === s) close(s); else media.load.call(el); };
  };
})();
