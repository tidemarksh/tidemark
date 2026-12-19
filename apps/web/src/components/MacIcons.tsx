// Original Tidemark Linux desktop icon set:
// Unified 120×120 squircle geometry, subtle specular bevels, and neutral Linux-native glyphs
// (zero Apple/macOS or Microsoft trademark imagery).

import type { AppId } from "../wm/catalog.ts";

export function TidemarkMenuGlyph() {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" aria-hidden="true" fill="currentColor">
      <path d="M3 7.5a1.5 1.5 0 0 1 1.5-1.5h9a1.5 1.5 0 1 1 0 3h-9A1.5 1.5 0 0 1 3 7.5Zm.2 5.4c1.3-1.4 2.9-1.4 4.2 0 .7.7 1.3.7 2 0 1.3-1.4 2.9-1.4 4.2 0 .7.7 1.3.7 2 0 1.3-1.4 2.9-1.4 4.2 0a1.2 1.2 0 1 1-1.7 1.7c-.5-.5-.9-.5-1.4 0-1.3 1.4-2.9 1.4-4.2 0-.7-.7-1.3-.7-2 0-1.3 1.4-2.9 1.4-4.2 0-.5-.5-.9-.5-1.4 0a1.2 1.2 0 1 1-1.7-1.7Zm0 4.6c1.3-1.4 2.9-1.4 4.2 0 .7.7 1.3.7 2 0 1.3-1.4 2.9-1.4 4.2 0 .7.7 1.3.7 2 0 1.3-1.4 2.9-1.4 4.2 0a1.2 1.2 0 1 1-1.7 1.7c-.5-.5-.9-.5-1.4 0-1.3 1.4-2.9 1.4-4.2 0-.7-.7-1.3-.7-2 0-1.3 1.4-2.9 1.4-4.2 0-.5-.5-.9-.5-1.4 0a1.2 1.2 0 1 1-1.7-1.7Z" />
    </svg>
  );
}

export function ControlCenterGlyph() {
  return (
    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" aria-hidden="true">
      <rect x="2.5" y="4" width="19" height="6.6" rx="3.3" stroke="currentColor" stroke-width="1.65" />
      <circle cx="8" cy="7.3" r="2.2" fill="currentColor" />
      <rect x="2.5" y="13.4" width="19" height="6.6" rx="3.3" stroke="currentColor" stroke-width="1.65" />
      <circle cx="16" cy="16.7" r="2.2" fill="currentColor" />
    </svg>
  );
}

export function MacAppIcon(props: { kind: AppId | "launchpad" | "vm"; size?: number; fill?: boolean }) {
  const s = () => props.size ?? 52;
  const style = () => (props.fill ? undefined : { width: `${s()}px`, height: `${s()}px`, "flex-shrink": 0 });
  const cls = () => (props.fill ? "mac-icon-svg mac-icon-fill" : "mac-icon-svg");

  if (props.kind === "files") {
    return (
      <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
        <defs>
          <linearGradient id="tm-files-bg" x1="0" y1="0" x2="0.2" y2="1">
            <stop offset="0%" stop-color="#38bdf8" />
            <stop offset="55%" stop-color="#0284c7" />
            <stop offset="100%" stop-color="#1d4ed8" />
          </linearGradient>
          <linearGradient id="tm-files-tab" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#e0f2fe" />
            <stop offset="100%" stop-color="#bae6fd" />
          </linearGradient>
          <linearGradient id="tm-files-front" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#ffffff" stop-opacity="0.98" />
            <stop offset="100%" stop-color="#dbeafe" stop-opacity="0.94" />
          </linearGradient>
        </defs>
        <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#tm-files-bg)" />
        {/* Folder back tab */}
        <path
          d="M26 39a8 8 0 0 1 8-8h18.5a7 7 0 0 1 5.3 2.4l3.6 4.1a5 5 0 0 0 3.8 1.7H86a8 8 0 0 1 8 8v33a8 8 0 0 1-8 8H34a8 8 0 0 1-8-8V39Z"
          fill="url(#tm-files-tab)"
          opacity="0.92"
        />
        {/* Folder front glass body */}
        <rect x="26" y="45" width="68" height="44" rx="9" fill="url(#tm-files-front)" />
        {/* Subtle crease line & minimalist folder latch */}
        <line x1="28" y1="53" x2="92" y2="53" stroke="rgba(2,132,199,0.16)" stroke-width="1.2" />
        <rect x="50" y="63" width="20" height="4.2" rx="2.1" fill="#0284c7" opacity="0.45" />
        <rect
          x="7.5"
          y="7.5"
          width="105"
          height="105"
          rx="23.5"
          fill="none"
          stroke="rgba(255,255,255,0.34)"
          stroke-width="1"
        />
      </svg>
    );
  }

  if (props.kind === "launchpad") {
    return (
      <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
        <defs>
          <linearGradient id="tm-apps-bg" x1="0" y1="0" x2="0.15" y2="1">
            <stop offset="0%" stop-color="#f1f5f9" />
            <stop offset="55%" stop-color="#cbd5e1" />
            <stop offset="100%" stop-color="#94a3b8" />
          </linearGradient>
        </defs>
        <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#tm-apps-bg)" />
        {/* Clean 3x3 monochrome-tinted tile matrix */}
        <g>
          <rect x="25" y="25" width="19" height="19" rx="5.5" fill="#0f172a" opacity="0.82" />
          <rect x="50.5" y="25" width="19" height="19" rx="5.5" fill="#0284c7" />
          <rect x="76" y="25" width="19" height="19" rx="5.5" fill="#0f172a" opacity="0.82" />
          <rect x="25" y="50.5" width="19" height="19" rx="5.5" fill="#0d9488" />
          <rect x="50.5" y="50.5" width="19" height="19" rx="5.5" fill="#0f172a" opacity="0.88" />
          <rect x="76" y="50.5" width="19" height="19" rx="5.5" fill="#4f46e5" />
          <rect x="25" y="76" width="19" height="19" rx="5.5" fill="#0f172a" opacity="0.82" />
          <rect x="50.5" y="76" width="19" height="19" rx="5.5" fill="#334155" />
          <rect x="76" y="76" width="19" height="19" rx="5.5" fill="#0f172a" opacity="0.82" />
        </g>
        <rect
          x="7.5"
          y="7.5"
          width="105"
          height="105"
          rx="23.5"
          fill="none"
          stroke="rgba(255,255,255,0.65)"
          stroke-width="1"
        />
      </svg>
    );
  }

  if (props.kind === "terminal") {
    return (
      <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
        <defs>
          <linearGradient id="tm-term-bevel" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#6b7280" />
            <stop offset="45%" stop-color="#374151" />
            <stop offset="100%" stop-color="#18181b" />
          </linearGradient>
          <linearGradient id="tm-term-scr" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#1c1f26" />
            <stop offset="100%" stop-color="#0b0d11" />
          </linearGradient>
        </defs>
        <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#tm-term-bevel)" />
        <rect x="13" y="13" width="94" height="94" rx="18" fill="url(#tm-term-scr)" />
        {/* Sharp prompt chevron & teal underscore cursor */}
        <path
          d="M31 44l18 14-18 14"
          fill="none"
          stroke="#f8fafc"
          stroke-width="6.5"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
        <line x1="57" y1="73" x2="84" y2="73" stroke="#2dd4bf" stroke-width="6.5" stroke-linecap="round" />
        <rect
          x="7.5"
          y="7.5"
          width="105"
          height="105"
          rx="23.5"
          fill="none"
          stroke="rgba(255,255,255,0.28)"
          stroke-width="1"
        />
      </svg>
    );
  }

  if (props.kind === "editor") {
    return (
      <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
        <defs>
          <linearGradient id="tm-code-bg" x1="0" y1="0" x2="0.2" y2="1">
            <stop offset="0%" stop-color="#6366f1" />
            <stop offset="55%" stop-color="#4338ca" />
            <stop offset="100%" stop-color="#1e1b4b" />
          </linearGradient>
        </defs>
        <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#tm-code-bg)" />
        {/* Crisp </> open-source code glyph */}
        <path
          d="M44 42L27 60l17 18"
          fill="none"
          stroke="#ffffff"
          stroke-width="6.5"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
        <path
          d="M76 42l17 18-17 18"
          fill="none"
          stroke="#ffffff"
          stroke-width="6.5"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
        <line x1="65" y1="36" x2="55" y2="84" stroke="#93c5fd" stroke-width="6" stroke-linecap="round" />
        <rect
          x="7.5"
          y="7.5"
          width="105"
          height="105"
          rx="23.5"
          fill="none"
          stroke="rgba(255,255,255,0.3)"
          stroke-width="1"
        />
      </svg>
    );
  }

  if (props.kind === "ports") {
    return (
      <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
        <defs>
          <linearGradient id="tm-ports-bg" x1="0" y1="0" x2="0.2" y2="1">
            <stop offset="0%" stop-color="#14b8a6" />
            <stop offset="55%" stop-color="#0f766e" />
            <stop offset="100%" stop-color="#134e4a" />
          </linearGradient>
        </defs>
        <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#tm-ports-bg)" />
        {/* Clean minimalist network globe + live port node */}
        <circle cx="60" cy="60" r="31" fill="none" stroke="rgba(255,255,255,0.92)" stroke-width="4.2" />
        <ellipse cx="60" cy="60" rx="15" ry="31" fill="none" stroke="rgba(255,255,255,0.78)" stroke-width="3.2" />
        <line x1="29" y1="60" x2="91" y2="60" stroke="rgba(255,255,255,0.78)" stroke-width="3.2" />
        <path
          d="M34 45c8 3.5 17 5.2 26 5.2s18-1.7 26-5.2M34 75c8-3.5 17-5.2 26-5.2s18 1.7 26 5.2"
          fill="none"
          stroke="rgba(255,255,255,0.55)"
          stroke-width="2.6"
        />
        <circle cx="83" cy="39" r="7" fill="#fde047" stroke="#0f766e" stroke-width="3" />
        <rect
          x="7.5"
          y="7.5"
          width="105"
          height="105"
          rx="23.5"
          fill="none"
          stroke="rgba(255,255,255,0.32)"
          stroke-width="1"
        />
      </svg>
    );
  }

  if (props.kind === "monitor") {
    return (
      <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
        <defs>
          <linearGradient id="am-bevel" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#6e737d" />
            <stop offset="50%" stop-color="#3a3d45" />
            <stop offset="100%" stop-color="#1f2126" />
          </linearGradient>
          <linearGradient id="am-scr" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#17241e" />
            <stop offset="100%" stop-color="#09110d" />
          </linearGradient>
          <filter id="am-glow" x="-20%" y="-20%" width="140%" height="140%">
            <feGaussianBlur stdDeviation="2.2" result="blur" />
            <feMerge>
              <feMergeNode in="blur" />
              <feMergeNode in="SourceGraphic" />
            </feMerge>
          </filter>
        </defs>
        <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#am-bevel)" />
        <rect x="13" y="13" width="94" height="94" rx="18" fill="url(#am-scr)" />
        <g stroke="rgba(48,209,88,0.12)" stroke-width="1">
          <line x1="15" y1="36" x2="105" y2="36" />
          <line x1="15" y1="60" x2="105" y2="60" />
          <line x1="15" y1="84" x2="105" y2="84" />
          <line x1="40" y1="15" x2="40" y2="105" />
          <line x1="60" y1="15" x2="60" y2="105" />
          <line x1="80" y1="15" x2="80" y2="105" />
        </g>
        <path
          d="M17 62h22l8-25 11 47 10-31 7 9h28"
          fill="none"
          stroke="#30d158"
          stroke-width="4.8"
          stroke-linecap="round"
          stroke-linejoin="round"
          filter="url(#am-glow)"
        />
        <rect
          x="7.5"
          y="7.5"
          width="105"
          height="105"
          rx="23.5"
          fill="none"
          stroke="rgba(255,255,255,0.28)"
          stroke-width="1"
        />
      </svg>
    );
  }

  if (props.kind === "about") {
    return (
      <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
        <defs>
          <linearGradient id="tm-set-bg" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stop-color="#9ca3af" />
            <stop offset="50%" stop-color="#64748b" />
            <stop offset="100%" stop-color="#334155" />
          </linearGradient>
        </defs>
        <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#tm-set-bg)" />
        {/* Precision control sliders */}
        <g stroke="#ffffff" stroke-width="5.2" stroke-linecap="round">
          <line x1="30" y1="39" x2="90" y2="39" opacity="0.45" />
          <line x1="30" y1="39" x2="54" y2="39" />
          <line x1="30" y1="60" x2="90" y2="60" opacity="0.45" />
          <line x1="30" y1="60" x2="72" y2="60" />
          <line x1="30" y1="81" x2="90" y2="81" opacity="0.45" />
          <line x1="30" y1="81" x2="46" y2="81" />
        </g>
        <circle cx="54" cy="39" r="8.5" fill="#ffffff" />
        <circle cx="72" cy="60" r="8.5" fill="#ffffff" />
        <circle cx="46" cy="81" r="8.5" fill="#ffffff" />
        <rect
          x="7.5"
          y="7.5"
          width="105"
          height="105"
          rx="23.5"
          fill="none"
          stroke="rgba(255,255,255,0.36)"
          stroke-width="1"
        />
      </svg>
    );
  }

  return (
    <svg width={s()} height={s()} style={style()} viewBox="0 0 120 120" class={cls()} aria-hidden="true">
      <defs>
        <linearGradient id="vm-bg" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#2c3e55" />
          <stop offset="100%" stop-color="#101926" />
        </linearGradient>
      </defs>
      <rect x="7" y="7" width="106" height="106" rx="24" fill="url(#vm-bg)" />
      <rect x="22" y="24" width="76" height="53" rx="7" fill="#0c1522" stroke="#cbd5e1" stroke-width="3.2" />
      <path d="M47 77v11M73 77v11M39 89h42" stroke="#cbd5e1" stroke-width="3.2" stroke-linecap="round" />
      <path d="M33 41h28" stroke="#f59e0b" stroke-width="4.2" stroke-linecap="round" />
      <path d="M33 53q8-7 16 0t16 0t16 0" fill="none" stroke="#2dd4bf" stroke-width="3.2" stroke-linecap="round" />
      <path d="M33 64q8-7 16 0t16 0t16 0" fill="none" stroke="#38bdf8" stroke-width="3.2" stroke-linecap="round" />
      <rect
        x="7.5"
        y="7.5"
        width="105"
        height="105"
        rx="23.5"
        fill="none"
        stroke="rgba(255,255,255,0.25)"
        stroke-width="1"
      />
    </svg>
  );
}
