export function Logo({
  size = 30,
  withWordmark = false,
}: {
  size?: number;
  withWordmark?: boolean;
}) {
  const mark = (
    <svg
      viewBox="0 0 1024 1024"
      width={size}
      height={size}
      role="img"
      aria-label="Relay"
      className="logo-mark"
    >
      <rect width="1024" height="1024" rx="232" fill="currentColor" />
      <g transform="translate(0 14)">
        <g
          fill="none"
          stroke="#fff"
          strokeWidth="88"
          strokeLinecap="round"
          strokeLinejoin="round"
        >
          <path d="M 300 220 V 372 C 300 438 340 474 398 496 L 470 520" />
          <path d="M 512 220 V 546" />
          <path d="M 724 220 V 372 C 724 438 684 474 626 496 L 554 520" />
        </g>
        <g fill="#fff">
          <rect x="468" y="506" width="88" height="84" />
          <path d="M 380 580 L 512 820 L 644 580 Z" />
        </g>
      </g>
    </svg>
  );

  if (!withWordmark) return mark;

  return (
    <span className="logo">
      {mark}
      <span className="logo-text">
        <strong>Relay</strong>
        <small>for OpenCode</small>
      </span>
    </span>
  );
}
