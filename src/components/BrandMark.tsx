import type { SVGProps } from "react";

interface BrandMarkProps extends SVGProps<SVGSVGElement> {
  variant?: "brand" | "mono" | "framed";
}

export function BrandMark({
  variant = "framed",
  ...props
}: BrandMarkProps) {
  const showFrame = variant === "framed";
  const diamondColor =
    variant === "mono" ? "currentColor" : "var(--accent, #e5a952)";
  const tickColor =
    variant === "mono" ? "currentColor" : "var(--ink-muted, #8f97a9)";
  const arcColor =
    variant === "mono" ? "currentColor" : "var(--ink-primary, #f1f2f4)";

  return (
    <svg
      viewBox="0 0 24 24"
      width="24"
      height="24"
      aria-hidden="true"
      {...props}
    >
      {showFrame ? (
        <rect
          x="0.75"
          y="0.75"
          width="22.5"
          height="22.5"
          rx="5.5"
          fill="var(--bg-surface, #15181d)"
          stroke="var(--border-strong, rgba(240,242,245,0.2))"
          strokeWidth="1"
        />
      ) : null}
      <path
        d="M 5.418 8.2 A 7.6 7.6 0 0 1 18.582 8.2"
        fill="none"
        stroke={arcColor}
        strokeWidth="2"
        strokeLinecap="round"
      />
      <path
        d="M 18.582 15.8 A 7.6 7.6 0 0 1 5.418 15.8"
        fill="none"
        stroke={arcColor}
        strokeWidth="2"
        strokeLinecap="round"
      />
      <line
        x1="4.7"
        y1="12"
        x2="7.5"
        y2="12"
        stroke={tickColor}
        strokeWidth="1.7"
        strokeLinecap="round"
      />
      <line
        x1="16.5"
        y1="12"
        x2="19.3"
        y2="12"
        stroke={tickColor}
        strokeWidth="1.7"
        strokeLinecap="round"
      />
      <path d="M 12 7.6 L 14.9 12 L 12 16.4 L 9.1 12 Z" fill={diamondColor} />
    </svg>
  );
}
