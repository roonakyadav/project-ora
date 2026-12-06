import type { SVGProps } from "react";

type IconProps = SVGProps<SVGSVGElement> & {
  size?: number;
};

function baseProps(size: number, rest: SVGProps<SVGSVGElement>): SVGProps<SVGSVGElement> {
  return {
    viewBox: "0 0 16 16",
    width: size,
    height: size,
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.5,
    strokeLinecap: "round",
    strokeLinejoin: "round",
    "aria-hidden": true,
    ...rest,
  };
}

export function IconBolt({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M8.8 1.6 3.7 8.8h4l-.7 5.6 5.3-7.2H8.2l.6-5.6Z" />
    </svg>
  );
}

export function IconSliders({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M2.5 5h1.5m3 0h6.5M2.5 11h6.5m3 0h1.5" />
      <circle cx="5.5" cy="5" r="1.5" />
      <circle cx="10.5" cy="11" r="1.5" />
    </svg>
  );
}

export function IconTrayDown({ size = 15, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M8 2.5v7.2M5.2 7.2 8 10l2.8-2.8M2.8 11.5v1.3a1 1 0 0 0 1 1h8.4a1 1 0 0 0 1-1v-1.3" />
    </svg>
  );
}

export function IconArrowLeft({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M9.8 3.4 5.2 8l4.6 4.6" />
    </svg>
  );
}

export function IconPlus({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M8 3.2v9.6M3.2 8h9.6" />
    </svg>
  );
}

export function IconCheck({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="m3.3 8.3 3 3 6.4-6.8" strokeWidth="1.75" />
    </svg>
  );
}

export function IconClose({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="m4.2 4.2 7.6 7.6m0-7.6-7.6 7.6" />
    </svg>
  );
}

export function IconLock({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <rect x="3.5" y="7" width="9" height="6.5" rx="1.5" />
      <path d="M5.5 7V5.2a2.5 2.5 0 0 1 5 0V7" />
    </svg>
  );
}

export function IconAlert({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M8 2.3 14 13H2L8 2.3Z" />
      <path d="M8 6.4v2.8m0 2.1h.01" />
    </svg>
  );
}

export function IconSync({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M12.8 6.5A5 5 0 0 0 3.7 5.2M3.2 2.8v2.7h2.7M3.2 9.5a5 5 0 0 0 9.1 1.3m.5 2.4v-2.7h-2.7" />
    </svg>
  );
}

export function IconImport({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M8 2.4v7.1M5.4 7l2.6 2.6L10.6 7M2.6 10.6v2.1a1 1 0 0 0 1 1h8.8a1 1 0 0 0 1-1v-2.1" />
    </svg>
  );
}

export function IconConflict({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <circle cx="4.5" cy="3.8" r="1.4" />
      <circle cx="11.5" cy="12.2" r="1.4" />
      <path d="M4.5 5.2v6.6a1.4 1.4 0 1 1 0 2.8m0-9.4c0 2.8 7 1.6 7 5.6" />
    </svg>
  );
}

export function IconClock({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <circle cx="8" cy="8" r="5.6" />
      <path d="M8 4.9V8l2.2 1.4" />
    </svg>
  );
}

export function IconSnooze({ size = 12, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M10.4 3.2A5.3 5.3 0 1 0 13.1 11a4.5 4.5 0 0 1-2.7-7.8Z" />
    </svg>
  );
}

export function IconCopy({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.4" />
      <path d="M10.5 5.5V4a1 1 0 0 0-1-1H4a1 1 0 0 0-1 1v5.5a1 1 0 0 0 1 1h1.5" />
    </svg>
  );
}

export function IconEye({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M1.8 8s2.3-4.2 6.2-4.2S14.2 8 14.2 8s-2.3 4.2-6.2 4.2S1.8 8 1.8 8Z" />
      <circle cx="8" cy="8" r="1.7" />
    </svg>
  );
}

export function IconEyeOff({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M2.5 2.5 13.5 13.5M6.3 4.2A6.5 6.5 0 0 1 8 3.9c3.9 0 6.2 4.1 6.2 4.1a9.8 9.8 0 0 1-2.1 2.6M4.1 5.4A9.8 9.8 0 0 0 1.8 8s2.3 4.1 6.2 4.1c.8 0 1.5-.1 2.2-.4" />
    </svg>
  );
}

export function IconShield({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M8 2.1 13 4v3.8c0 3.1-2.1 5.3-5 6.2-2.9-.9-5-3.1-5-6.2V4l5-1.9Z" />
      <path d="m5.8 8 1.5 1.5 2.9-3" />
    </svg>
  );
}

export function IconQr({ size = 14, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <rect x="2.5" y="2.5" width="4.2" height="4.2" rx="0.8" />
      <rect x="9.3" y="2.5" width="4.2" height="4.2" rx="0.8" />
      <rect x="2.5" y="9.3" width="4.2" height="4.2" rx="0.8" />
      <path d="M9.6 9.6h1.5v1.5H9.6Zm2.5 2.5h1.4v1.4h-1.4Zm-2.5 1.4h1.4m1.5-3.9h1" />
    </svg>
  );
}

export function IconSun({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <circle cx="8" cy="8" r="2.7" />
      <path d="M8 2.1v1.3m0 9.2v1.3M2.1 8h1.3m9.2 0h1.3M3.8 3.8l1 1m6.4 6.4 1 1m0-8.4-1 1M4.8 11.2l-1 1" />
    </svg>
  );
}

export function IconMoon({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <path d="M10.8 2.6A5.6 5.6 0 1 0 13.4 11a4.7 4.7 0 0 1-2.6-8.4Z" />
    </svg>
  );
}

export function IconMonitor({ size = 13, ...rest }: IconProps) {
  return (
    <svg {...baseProps(size, rest)}>
      <rect x="2.2" y="3" width="11.6" height="7.8" rx="1.2" />
      <path d="M5.5 13h5M8 10.8V13" />
    </svg>
  );
}
