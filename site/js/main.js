/* ============================================================
   Swivox 官网 · 交互主脚本
   - GSAP 入场与滚动编排（横向实拍、数字滚动、进度条）
   - 打字粒子特效（彩虹 / 烟花 / 星光）
   - 终端打字机、卡片 3D 倾斜、磁吸按钮
   所有效果遵循 prefers-reduced-motion，库缺失时自动降级。
   ============================================================ */

(function () {
  "use strict";

  var REDUCED = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  var HAS_GSAP = typeof window.gsap !== "undefined";
  var HAS_ST = HAS_GSAP && typeof window.ScrollTrigger !== "undefined";

  if (HAS_ST) window.gsap.registerPlugin(window.ScrollTrigger);
  if (!HAS_GSAP || REDUCED) document.body.classList.add("no-anim");

  /* ---------------- 顶栏滚动态 ---------------- */

  var nav = document.getElementById("siteNav");
  function onScrollNav() {
    nav.classList.toggle("scrolled", window.scrollY > 30);
  }
  window.addEventListener("scroll", onScrollNav, { passive: true });
  onScrollNav();

  /* ---------------- 极光叠层 ---------------- */

  if (window.SwivoxNebula) {
    var heroCanvas = document.getElementById("nebula");
    var ctaCanvas = document.getElementById("nebula2");
    if (heroCanvas) window.SwivoxNebula.attach(heroCanvas, { intensity: 0.82, seed: 7.3 });
    if (ctaCanvas) window.SwivoxNebula.attach(ctaCanvas, { intensity: 0.55, seed: 21.7 });
  }

  /* ---------------- Hero 入场 ---------------- */

  if (HAS_GSAP && !REDUCED) {
    var tl = window.gsap.timeline({ defaults: { ease: "power4.out" } });
    tl.to(".hero-title .w", { y: 0, duration: 1.15, stagger: 0.09 }, 0.15)
      .to(".hero .eyebrow", { opacity: 1, y: 0, duration: 0.8 }, 0.35)
      .to(".hero-sub", { opacity: 1, y: 0, duration: 0.9 }, 0.7)
      .to(".hero-cta", { opacity: 1, y: 0, duration: 0.9 }, 0.85)
      .to(".hero-stats", { opacity: 1, y: 0, duration: 0.9 }, 1.0);

    // 背景照片缓慢推近
    window.gsap.to(".hero-photo", {
      scale: 1.02, duration: 18, ease: "sine.inOut", yoyo: true, repeat: -1
    });
  }

  /* ---------------- 数字滚动 ---------------- */

  function formatCount(el, v) {
    var fmt = el.getAttribute("data-format");
    var suffix = el.getAttribute("data-suffix") || "";
    if (fmt === "wan") return (v / 10000).toFixed(1) + "w";
    if (fmt === "m") return v.toFixed(0) + "M";
    return Math.round(v).toLocaleString("en-US") + suffix;
  }

  var counters = document.querySelectorAll("[data-count]");
  counters.forEach(function (el) {
    var target = parseFloat(el.getAttribute("data-count"));
    if (!HAS_GSAP || REDUCED) { el.textContent = formatCount(el, target); return; }
    var state = { v: 0 };
    window.gsap.to(state, {
      v: target,
      duration: 2.2,
      delay: 1.15,
      ease: "power3.out",
      onUpdate: function () { el.textContent = formatCount(el, state.v); }
    });
  });

  /* ---------------- 通用区块入场 ---------------- */

  if (HAS_ST && !REDUCED) {
    window.gsap.utils.toArray(".section-head, .fcard, .composer, .term, .bars, .dl-card, .cta-inner h2, .cta-sub, .cta-note").forEach(function (el) {
      window.gsap.from(el, {
        opacity: 0,
        y: 34,
        duration: 0.95,
        ease: "power3.out",
        scrollTrigger: { trigger: el, start: "top 86%", once: true }
      });
    });
  }

  /* ---------------- 横向实拍 ---------------- */

  var track = document.getElementById("showcaseTrack");
  var pinWrap = document.getElementById("showcasePin");
  if (track && pinWrap) {
    if (HAS_ST && !REDUCED) {
      var getDist = function () {
        return Math.max(0, track.scrollWidth - window.innerWidth + 48);
      };
      window.gsap.to(track, {
        x: function () { return -getDist(); },
        ease: "none",
        scrollTrigger: {
          trigger: ".showcase",
          start: "top top",
          end: function () { return "+=" + (getDist() + window.innerHeight * 0.35); },
          pin: true,
          scrub: 0.6,
          invalidateOnRefresh: true,
          anticipatePin: 1
        }
      });
    } else {
      // 降级：允许手动横向滚动
      var scroller = track.parentElement;
      scroller.style.overflowX = "auto";
      track.style.width = "max-content";
    }
  }

  /* ---------------- 终端打字机 ---------------- */

  (function termTyper() {
    var body = document.querySelector("#term .term-body code");
    var out = document.getElementById("termOut");
    if (!body) return;
    var full = body.textContent;
    if (!HAS_ST || REDUCED) {
      if (out) out.classList.add("show");
      return;
    }
    body.textContent = "";
    var caret = document.createElement("span");
    caret.className = "caret";
    body.appendChild(caret);
    var started = false;

    function colorize(text) {
      return text
        .replace(/&/g, "&amp;").replace(/</g, "&lt;")
        .replace(/(#.*)$/gm, '<span class="t-cm">$1</span>')
        .replace(/(\[[0-9]+[KM]?\])/g, '<span class="t-hl">$1</span>');
    }

    window.ScrollTrigger.create({
      trigger: "#term",
      start: "top 74%",
      once: true,
      onEnter: function () {
        if (started) return;
        started = true;
        var i = 0;
        var timer = setInterval(function () {
          i += 1;
          var slice = full.slice(0, i);
          body.innerHTML = colorize(slice);
          body.appendChild(caret);
          if (i >= full.length) {
            clearInterval(timer);
            setTimeout(function () {
              caret.remove();
              if (out) out.classList.add("show");
              body.innerHTML = colorize(full);
            }, 420);
          }
        }, 26);
      }
    });
  })();

  /* ---------------- 窗口对比进度条 ---------------- */

  (function bars() {
    var rows = document.querySelectorAll(".bar-row");
    if (!rows.length) return;
    if (!HAS_ST || REDUCED) {
      rows.forEach(function (r) {
        r.querySelector(".bar-fill").style.width = r.getAttribute("data-pct") + "%";
      });
      return;
    }
    window.ScrollTrigger.create({
      trigger: ".bars",
      start: "top 82%",
      once: true,
      onEnter: function () {
        rows.forEach(function (r, idx) {
          window.gsap.to(r.querySelector(".bar-fill"), {
            width: r.getAttribute("data-pct") + "%",
            duration: 1.5,
            delay: idx * 0.18,
            ease: "power4.out"
          });
        });
      }
    });
  })();

  /* ---------------- 卡片 3D 倾斜 + 光斑跟随 ---------------- */

  (function tilt() {
    if (REDUCED || !window.matchMedia("(pointer: fine)").matches) return;
    document.querySelectorAll(".tilt").forEach(function (card) {
      var rect = null;
      var raf = 0;
      var rx = 0, ry = 0, tx = 0, ty = 0;

      function loop() {
        raf = 0;
        rx += (tx - rx) * 0.12;
        ry += (ty - ry) * 0.12;
        card.style.transform =
          "perspective(900px) rotateX(" + rx.toFixed(2) + "deg) rotateY(" + ry.toFixed(2) + "deg) translateZ(0)";
        if (Math.abs(tx - rx) > 0.01 || Math.abs(ty - ry) > 0.01) raf = requestAnimationFrame(loop);
      }
      function kick() { if (!raf) raf = requestAnimationFrame(loop); }

      card.addEventListener("pointerenter", function () {
        rect = card.getBoundingClientRect();
      });
      card.addEventListener("pointermove", function (ev) {
        if (!rect) return;
        var px = (ev.clientX - rect.left) / rect.width;
        var py = (ev.clientY - rect.top) / rect.height;
        ty = (px - 0.5) * 7;
        tx = (0.5 - py) * 7;
        card.style.setProperty("--mx", (px * 100).toFixed(1) + "%");
        card.style.setProperty("--my", (py * 100).toFixed(1) + "%");
        kick();
      });
      card.addEventListener("pointerleave", function () {
        tx = 0; ty = 0; rect = null;
        kick();
      });
    });
  })();

  /* ---------------- 磁吸按钮 ---------------- */

  (function magnetic() {
    if (REDUCED || !HAS_GSAP || !window.matchMedia("(pointer: fine)").matches) return;
    document.querySelectorAll(".magnetic").forEach(function (btn) {
      btn.addEventListener("pointermove", function (ev) {
        var rect = btn.getBoundingClientRect();
        window.gsap.to(btn, {
          x: (ev.clientX - rect.left - rect.width / 2) * 0.22,
          y: (ev.clientY - rect.top - rect.height / 2) * 0.32,
          duration: 0.5,
          ease: "power3.out"
        });
      });
      btn.addEventListener("pointerleave", function () {
        window.gsap.to(btn, { x: 0, y: 0, duration: 0.7, ease: "elastic.out(1, 0.45)" });
      });
    });
  })();

  /* ---------------- 供应商接入方式分段切换 ---------------- */

  (function modes() {
    var seg = document.querySelector(".seg");
    var pill = document.querySelector(".seg-pill");
    var panel = document.getElementById("modePanel");
    if (!seg || !panel) return;
    var title = document.getElementById("modeTitle");
    var desc = document.getElementById("modeDesc");
    var points = document.getElementById("modePoints");
    var route = document.getElementById("modeRoute");

    var EN = document.documentElement.lang === "en";
    var MODES = EN ? {
      official: {
        title: "Multi-service accounts & hot-switch",
        desc: "Enable official provider plugins on demand to manage multiple OAuth accounts, live 5h / 7d quotas, and instant sign-in-free switching backed by Lamplighter auto-ignition.",
        points: [
          "OAuth PKCE multi-account sign-in, import & encrypted multi-export",
          "Live 5h / 7d quota tracking with Lamplighter 5h auto-ignition",
          "Seamless hot-switching & per-account device fingerprint isolation"
        ],
        nodes: ["You", "Swivox", "Plugin", "AI Client"]
      },
      hybrid: {
        title: "API aggregation, failover & protocol relay",
        desc: "Bind compatible APIs to accounts or run standalone relay, failover, and cross-provider model aggregation profiles with local protocol conversion and per-model context windows.",
        points: [
          "Account-bound API, pure API, failover & model aggregation",
          "Local protocol conversion proxy & Provider Doctor diagnostics",
          "Per-model context limits (128K–2M) & auto-compaction thresholds"
        ],
        nodes: ["AI Client", "Swivox Proxy", "Failover / Aggregate", "Upstreams"]
      },
      api: {
        title: "Isolated proxy slots & no-TUN process routing",
        desc: "Assign separate proxy pool nodes to the host, each client, OAuth flows, background ignition, or individual accounts — routing per-process traffic without a global TUN adapter.",
        points: [
          "Unified proxy node pool with concurrent latency testing",
          "Per-service, per-purpose & per-account isolated proxy overrides",
          "No-TUN per-process transparent proxy with remote DNS anti-pollution"
        ],
        nodes: ["Client Process", "No-TUN Router", "Proxy Pool", "Target Endpoint"]
      },
      agg: {
        title: "Open Plugin API v1 (any language)",
        desc: "Write third-party provider plugins in Rust, Go, Node.js, Python, or any language over newline-delimited JSON-RPC 2.0 (--stdio-rpc) and inherit native GPUI panels automatically.",
        points: [
          "Language-agnostic --stdio-rpc JSON-RPC 2.0 protocol",
          "Zero frontend code: reuse native GPUI accounts, quotas, MCP & Skills views",
          "Distribute via .zip URL or custom index.json feed with auto-rollback"
        ],
        nodes: ["Swivox Host", "stdio-rpc v1", "3rd-Party Plugin", "Your Service"]
      }
    } : {
      official: {
        title: "多服务账号与无感热切",
        desc: "按需启用对应服务商插件，统一管理多个官方 OAuth 账号、实时 5h / 7d 配额与订阅等级，一键免重登切换并由点灯人自动守护重置窗口。",
        points: [
          "OAuth PKCE 多账号登录、导入与多选加密导出",
          "实时 5h / 7d 配额查询与点灯人自动点火联动",
          "免浏览器重登热切号与单账号独立设备指纹隔离"
        ],
        nodes: ["You", "Swivox", "Plugin", "AI Client"]
      },
      hybrid: {
        title: "API 聚合、故障转移与协议路由",
        desc: "支持官方账号绑定第三方 API、纯 API、多上游故障转移与跨供应商模型聚合，内置本地协议转换代理与每模型独立上下文窗口目录。",
        points: [
          "官方绑定 API、纯 API、故障转移与跨供应商模型聚合",
          "本地协议转换代理与 Provider Doctor 连通性诊断",
          "按模型粒度声明 128K–2M 上下文窗口与自动压缩阈值"
        ],
        nodes: ["AI Client", "Swivox 代理", "故障转移 / 聚合", "多上游服务"]
      },
      api: {
        title: "独立代理槽位与免 TUN 按进程路由",
        desc: "为宿主、各客户端实例、OAuth 授权、后台点火乃至单个账号分配物理隔离的代理池节点，支持免全局虚拟网卡（免 TUN）按进程透明代理。",
        points: [
          "统一代理节点池与并发延迟测速",
          "按服务、按用途、按单账号三级物理隔离代理覆盖",
          "免 TUN 按进程透明代理与远程域名解析防 DNS 污染"
        ],
        nodes: ["客户端进程", "免 TUN 路由", "全局代理池", "目标服务端点"]
      },
      agg: {
        title: "开放第三方插件协议（任意语言）",
        desc: "基于行分隔 JSON-RPC 2.0（--stdio-rpc）Plugin API v1，使用 Rust、Go、Node.js、Python 等任意语言即可编写插件并自动获得原生 GPUI 界面。",
        points: [
          "跨语言 --stdio-rpc（JSON-RPC 2.0）标准进程间协议",
          "零前端代码复用原生 GPUI 账号、配额、向导卡片与 MCP / Skills 面板",
          "支持本地目录、.zip 直链或自定义 index.json 仓库源分发与冒烟回滚"
        ],
        nodes: ["Swivox 宿主", "stdio-rpc v1", "第三方插件", "自有/社区服务"]
      }
    };

    function movePill(btn) {
      if (!pill) return;
      pill.style.width = btn.offsetWidth + "px";
      pill.style.transform = "translateX(" + (btn.offsetLeft - 5) + "px)";
    }

    function render(key, btn) {
      var m = MODES[key];
      if (!m) return;
      seg.querySelectorAll(".seg-btn").forEach(function (b) {
        var on = b === btn;
        b.classList.toggle("active", on);
        b.setAttribute("aria-selected", on ? "true" : "false");
      });
      movePill(btn);

      var apply = function () {
        title.textContent = m.title;
        desc.textContent = m.desc;
        points.innerHTML = m.points.map(function (p) { return "<li>" + p + "</li>"; }).join("");
        route.innerHTML = m.nodes.map(function (n, i) {
          var cls = "route-node" + (i === 0 ? " route-you" : i === m.nodes.length - 1 ? " route-hot" : "");
          var link = i < m.nodes.length - 1 ? '<span class="route-link"></span>' : "";
          return '<span class="' + cls + '">' + n + "</span>" + link;
        }).join("");
      };

      if (HAS_GSAP && !REDUCED) {
        window.gsap.to(panel, {
          opacity: 0, y: 10, duration: 0.18, ease: "power2.in",
          onComplete: function () {
            apply();
            window.gsap.to(panel, { opacity: 1, y: 0, duration: 0.32, ease: "power3.out" });
          }
        });
      } else {
        apply();
      }
    }

    var first = seg.querySelector(".seg-btn.active");
    requestAnimationFrame(function () { movePill(first); });
    window.addEventListener("resize", function () {
      movePill(seg.querySelector(".seg-btn.active"));
    });

    seg.addEventListener("click", function (ev) {
      var btn = ev.target.closest(".seg-btn");
      if (!btn || btn.classList.contains("active")) return;
      render(btn.getAttribute("data-mode"), btn);
    });
  })();

  /* ---------------- 最新动态（构建期注入的 CHANGELOG） ---------------- */

  (function releases() {
    var list = document.getElementById("relList");
    if (!list) return;
    var isEn = document.documentElement.lang === "en";
    fetch("data/releases.json", { cache: "no-store" })
      .then(function (r) { return r.ok ? r.json() : Promise.reject(new Error(r.status)); })
      .then(function (data) {
        var all = data.releases || [];
        if (all.length) {
          var latest = "v" + all[0].version;
          document.querySelectorAll("[data-site-version]").forEach(function (el) { el.textContent = latest; });
        }
        var rels = all.slice(0, 3);
        if (!rels.length) return;
        list.innerHTML = rels.map(function (rel, idx) {
          var items = rel.items.map(function (t) { return "<li>" + t + "</li>"; }).join("");
          return '<article class="rel-card' + (idx === 0 ? " latest" : "") + '">' +
            '<span class="rel-tag">' + (idx === 0 ? (isEn ? "● Latest · " : "● 最新 · ") : "") + "v" + rel.version + "</span>" +
            '<div class="rel-date">' + rel.date + "</div>" +
            "<ul>" + items + "</ul>" +
            '<a class="rel-more" href="https://github.com/aurorax-neo/swivox/releases/tag/v' + rel.version + '" target="_blank" rel="noopener">' + (isEn ? "View this release →" : "查看该版本 →") + "</a>" +
            "</article>";
        }).join("");
      })
      .catch(function () {
        list.innerHTML = isEn
          ? '<p class="rel-empty">Release notes could not be loaded. Check <a class="rel-more" href="https://github.com/aurorax-neo/swivox/releases" target="_blank" rel="noopener">Releases</a> for the latest version.</p>'
          : '<p class="rel-empty">更新摘要暂时无法加载，到 <a class="rel-more" href="https://github.com/aurorax-neo/swivox/releases" target="_blank" rel="noopener">Releases</a> 查看最新版本。</p>';
      });
  })();

  /* ---------------- 打字粒子特效 ---------------- */

  (function typingFx() {
    var canvas = document.getElementById("fx");
    var input = document.getElementById("composerInput");
    if (!canvas || !input) return;
    var ctx = canvas.getContext("2d");
    var dpr = Math.min(window.devicePixelRatio || 1, 2);
    var particles = [];
    var hue = 0;
    var running = false;
    var raf = 0;

    function resize() {
      canvas.width = window.innerWidth * dpr;
      canvas.height = window.innerHeight * dpr;
      canvas.style.width = window.innerWidth + "px";
      canvas.style.height = window.innerHeight + "px";
    }
    window.addEventListener("resize", resize);
    resize();

    // 依据按键与上下文挑一种手感：enter=烟花，长句=星光，其余=彩虹粒子
    function spawn(x, y, kind, key) {
      if (REDUCED) return;
      var n = kind === "burst" ? 26 : kind === "spark" ? 10 : 7;
      for (var i = 0; i < n; i++) {
        var a, sp, life, size, col, grav;
        if (kind === "burst") {
          a = Math.random() * Math.PI * 2;
          sp = 1.8 + Math.random() * 4.4;
          life = 46 + Math.random() * 34;
          size = 1.6 + Math.random() * 2.4;
          col = "hsl(" + ((hue + Math.random() * 60 - 20 + 360) % 360) + " 95% 66%)";
          grav = 0.055;
        } else if (kind === "spark") {
          a = -Math.PI / 2 + (Math.random() - 0.5) * 1.7;
          sp = 0.6 + Math.random() * 1.8;
          life = 26 + Math.random() * 20;
          size = 1 + Math.random() * 1.8;
          col = Math.random() < 0.75 ? "#cfe4ff" : "#ffe9b8";
          grav = 0.012;
        } else {
          a = -Math.PI / 2 + (Math.random() - 0.5) * 2.4;
          sp = 0.8 + Math.random() * 2.6;
          life = 30 + Math.random() * 26;
          size = 1.4 + Math.random() * 2.2;
          col = "hsl(" + ((hue + Math.random() * 46) % 360) + " 92% 64%)";
          grav = 0.028;
        }
        particles.push({
          x: x, y: y,
          vx: Math.cos(a) * sp,
          vy: Math.sin(a) * sp,
          life: life, age: 0,
          size: size, color: col, grav: grav
        });
      }
      if (particles.length > 420) particles.splice(0, particles.length - 420);
      kick();
    }

    function caretPos() {
      var sel = window.getSelection();
      if (sel && sel.rangeCount) {
        var range = sel.getRangeAt(0).cloneRange();
        range.collapse(true);
        var rect = range.getClientRects()[0];
        if (rect) return { x: rect.left + rect.width, y: rect.top + rect.height * 0.5 };
      }
      var r = input.getBoundingClientRect();
      return { x: r.left + 40, y: r.top + 40 };
    }

    function kick() {
      if (!running && !REDUCED) {
        running = true;
        raf = requestAnimationFrame(frame);
      }
    }

    function frame() {
      raf = 0;
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      ctx.save();
      ctx.scale(dpr, dpr);
      ctx.globalCompositeOperation = "lighter";
      for (var i = particles.length - 1; i >= 0; i--) {
        var p = particles[i];
        p.age++;
        if (p.age >= p.life) { particles.splice(i, 1); continue; }
        p.vy += p.grav;
        p.vx *= 0.985;
        p.vy *= 0.99;
        p.x += p.vx;
        p.y += p.vy;
        var t = 1 - p.age / p.life;
        ctx.globalAlpha = t * t * 0.95;
        ctx.fillStyle = p.color;
        ctx.beginPath();
        ctx.arc(p.x, p.y, p.size * (0.5 + t * 0.8), 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.restore();
      ctx.globalAlpha = 1;
      if (particles.length) {
        raf = requestAnimationFrame(frame);
      } else {
        running = false;
        ctx.clearRect(0, 0, canvas.width, canvas.height);
      }
    }

    input.addEventListener("keydown", function (ev) {
      if (ev.key === "Tab") { ev.preventDefault(); return; }
      if (ev.key === "Enter") { ev.preventDefault(); document.execCommand("insertLineBreak"); }
      if (ev.metaKey || ev.ctrlKey || ev.altKey) return;
      hue = (hue + 11) % 360;
      // 等浏览器把字符插入后再取光标位置
      requestAnimationFrame(function () {
        var pos = caretPos();
        var kind = ev.key === "Enter" ? "burst"
          : (input.textContent.length % 24 > 18 ? "spark" : "rainbow");
        spawn(pos.x, pos.y, kind, ev.key);
      });
    });

    input.addEventListener("paste", function (ev) {
      ev.preventDefault();
      var text = (ev.clipboardData || window.clipboardData).getData("text/plain");
      document.execCommand("insertText", false, text);
      hue = (hue + 47) % 360;
      requestAnimationFrame(function () {
        var pos = caretPos();
        spawn(pos.x, pos.y, "burst");
      });
    });

    // 初次进入视口，欢迎烟花
    var welcomed = false;
    var io = new IntersectionObserver(function (entries) {
      if (entries[0].isIntersecting && !welcomed && !REDUCED) {
        welcomed = true;
        var r = input.getBoundingClientRect();
        hue = 205;
        setTimeout(function () { spawn(r.left + 70, r.top + 46, "burst"); }, 350);
        setTimeout(function () { spawn(r.left + r.width * 0.5, r.top + 60, "rainbow"); }, 650);
      }
    }, { threshold: 0.4 });
    io.observe(input);
  })();

  /* ---------------- 平滑锚点（顶栏偏移补偿） ---------------- */

  document.querySelectorAll("[data-nav]").forEach(function (a) {
    a.addEventListener("click", function (ev) {
      var id = a.getAttribute("href");
      if (!id || id.charAt(0) !== "#") return;
      var target = document.querySelector(id);
      if (!target) return;
      ev.preventDefault();
      var y = id === "#top" ? 0 : target.getBoundingClientRect().top + window.scrollY - 66;
      window.scrollTo({ top: y, behavior: REDUCED ? "auto" : "smooth" });
    });
  });

})();
