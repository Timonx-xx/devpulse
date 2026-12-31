import { useId, type MouseEvent as ReactMouseEvent } from "react";
import { RelayStage } from "./RelayStage";
import {
  WIDGET_STAGE_METRICS,
  yarnToneClassFor,
  type PopoverSide,
  type WidgetScene,
  type WidgetSize,
  type WidgetTaskItem,
} from "./widgetModel";

// 复用桌面端 21+ 官方 Agent SVG 图标资产，保证毛线球内品牌标与主界面完全一致
const AGENT_ASSETS = import.meta.glob<string>("../assets/agents/*.svg", {
  eager: true,
  query: "?inline",
  import: "default",
});

const AGENT_MARK_MAP: Record<string, string> = {
  codex: "codex-color",
  openai: "openai",
  chatgpt: "openai",
  claude: "claude-color",
  antigravity: "antigravity-color",
  gemini: "gemini-color",
  grok: "grok",
  opencode: "opencode",
  cursor: "cursor",
  copilot: "githubcopilot",
  goose: "goose",
  cline: "cline",
  kilo: "kilocode",
  amp: "amp-color",
  kiro: "kiro",
  qwen: "qwen-color",
  kimi: "kimi",
  deepseek: "deepseek-color",
  droid: "factory-droid",
  auggie: "auggie",
  codebuddy: "codebuddy-color",
  junie: "junie",
  aider: "aider",
};

/** 精确 Miaomo 蜷云官方原版主体 + 可摆动尾尖 */
export const MIAOMO_BODY_PATH =
  "M 512.00 272.00 C 576.00 272.00 624.00 254.00 676.00 218.00 C 698.00 202.00 726.00 206.00 742.00 232.00 C 786.00 306.00 822.00 408.00 822.00 520.00 A 310.00 310.00 0 0 1 821.96 525.06 C 821.55 549.80 808.75 559.54 788.23 573.37 C 784.35 575.84 772.52 583.85 764.98 588.16 C 757.43 592.47 750.30 595.75 742.93 599.22 C 735.57 602.68 727.95 605.99 720.81 608.95 C 713.68 611.91 706.80 614.54 700.12 616.99 C 693.45 619.45 687.02 621.63 680.78 623.69 C 674.54 625.75 668.53 627.60 662.69 629.36 C 656.84 631.12 651.21 632.72 645.71 634.27 C 640.22 635.82 634.91 637.26 629.72 638.66 C 624.53 640.06 619.50 641.38 614.59 642.68 C 609.67 643.98 604.89 645.23 600.21 646.45 C 595.53 647.67 590.97 648.86 586.51 649.99 C 582.06 651.12 577.69 652.24 573.49 653.24 C 569.29 654.25 565.15 655.25 561.31 656.02 C 557.47 656.79 554.07 657.39 550.47 657.86 C 546.87 658.34 543.28 658.66 539.70 658.86 C 536.12 659.05 532.54 659.11 528.99 659.03 C 525.45 658.96 521.91 658.74 518.42 658.40 C 514.93 658.05 511.47 657.58 508.05 656.97 C 504.63 656.37 501.25 655.64 497.93 654.79 C 494.60 653.94 491.32 652.96 488.11 651.87 C 484.90 650.78 481.74 649.57 478.65 648.25 C 475.57 646.94 472.54 645.50 469.60 643.97 C 466.66 642.44 463.79 640.80 461.00 639.07 C 458.22 637.34 455.51 635.50 452.90 633.59 C 450.28 631.67 447.75 629.66 445.32 627.57 C 442.89 625.49 440.55 623.31 438.31 621.08 C 436.07 618.84 433.93 616.52 431.90 614.14 C 429.86 611.77 427.92 609.32 426.10 606.83 C 424.27 604.33 422.55 601.78 420.94 599.18 C 419.33 596.59 417.83 593.94 416.44 591.26 C 415.05 588.59 413.77 585.86 412.60 583.12 C 411.43 580.38 410.38 577.60 409.44 574.81 C 408.50 572.03 407.67 569.21 406.95 566.40 C 406.24 563.58 405.63 560.75 405.14 557.92 C 404.65 555.09 404.27 552.26 404.00 549.44 C 403.73 546.62 403.58 543.80 403.52 541.01 C 403.47 538.21 403.53 535.43 403.69 532.67 C 403.85 529.92 404.12 527.18 404.48 524.49 C 404.85 521.79 405.32 519.12 405.89 516.49 C 406.45 513.86 407.12 511.27 407.87 508.73 C 408.62 506.19 409.48 503.69 410.41 501.25 C 411.34 498.81 412.37 496.42 413.47 494.09 C 414.58 491.76 415.77 489.49 417.03 487.29 C 418.29 485.08 419.63 482.93 421.04 480.86 C 422.45 478.79 423.93 476.79 425.47 474.86 C 427.01 472.93 428.62 471.07 430.27 469.29 C 431.93 467.51 433.65 465.81 435.42 464.19 C 437.18 462.57 439.00 461.02 440.86 459.57 C 442.71 458.11 444.62 456.73 446.55 455.44 C 448.48 454.15 450.46 452.94 452.45 451.82 C 454.45 450.70 456.47 449.67 458.52 448.72 C 460.56 447.77 462.63 446.91 464.71 446.14 C 466.78 445.36 468.88 444.68 470.97 444.07 C 473.07 443.47 475.18 442.96 477.28 442.53 C 479.38 442.10 481.48 441.75 483.58 441.49 C 485.67 441.22 487.76 441.05 489.83 440.95 C 491.90 440.85 493.96 440.84 496.00 440.90 C 498.03 440.96 500.06 441.10 502.05 441.31 C 504.04 441.53 506.01 441.82 507.94 442.18 C 509.87 442.55 511.78 442.98 513.64 443.48 C 515.50 443.99 517.34 444.56 519.12 445.19 C 520.91 445.82 522.66 446.53 524.36 447.28 C 526.06 448.04 527.71 448.85 529.32 449.72 C 530.92 450.59 532.48 451.52 533.98 452.49 C 535.48 453.46 536.93 454.48 538.33 455.55 C 539.72 456.61 541.06 457.72 542.34 458.87 C 543.62 460.01 544.85 461.20 546.01 462.41 C 547.17 463.63 548.27 464.88 549.32 466.16 C 550.36 467.43 551.34 468.74 552.26 470.07 C 553.18 471.39 554.03 472.74 554.83 474.10 C 555.62 475.46 556.36 476.84 557.03 478.23 C 557.70 479.62 558.30 481.02 558.85 482.42 C 559.40 483.83 559.88 485.24 560.31 486.65 C 560.73 488.05 561.10 489.46 561.40 490.87 C 561.71 492.27 561.95 493.67 562.14 495.06 C 562.33 496.44 562.46 497.82 562.54 499.18 C 562.62 500.55 562.64 501.90 562.61 503.23 C 562.58 504.55 562.50 505.87 562.37 507.16 C 562.24 508.44 562.06 509.71 561.83 510.95 C 561.61 512.19 561.34 512.60 561.02 514.58 C 560.71 516.57 559.94 520.11 559.95 522.87 C 559.96 525.63 560.34 528.48 561.06 531.15 C 561.78 533.81 562.89 536.47 564.28 538.86 C 565.66 541.25 567.42 543.53 569.38 545.47 C 571.33 547.42 573.62 549.17 576.02 550.54 C 578.41 551.92 581.07 553.01 583.74 553.72 C 586.41 554.43 589.27 554.80 592.03 554.79 C 594.79 554.79 597.64 554.40 600.31 553.68 C 602.97 552.96 605.63 551.85 608.02 550.47 C 610.41 549.08 612.69 547.32 614.63 545.37 C 616.58 543.41 618.33 541.12 619.70 538.73 C 621.08 536.33 622.05 533.60 622.88 531.00 C 623.71 528.40 624.16 525.80 624.66 523.15 C 625.16 520.50 625.57 517.82 625.88 515.11 C 626.19 512.41 626.41 509.67 626.52 506.92 C 626.64 504.18 626.66 501.40 626.57 498.63 C 626.49 495.85 626.30 493.06 626.02 490.27 C 625.73 487.48 625.34 484.67 624.85 481.88 C 624.36 479.09 623.76 476.30 623.06 473.52 C 622.36 470.75 621.56 467.98 620.66 465.23 C 619.75 462.49 618.74 459.76 617.63 457.06 C 616.52 454.36 615.31 451.68 613.99 449.05 C 612.68 446.41 611.26 443.80 609.75 441.24 C 608.24 438.68 606.62 436.15 604.91 433.68 C 603.20 431.22 601.39 428.79 599.49 426.43 C 597.60 424.07 595.60 421.75 593.52 419.51 C 591.43 417.27 589.26 415.09 587.00 412.98 C 584.74 410.88 582.39 408.83 579.97 406.88 C 577.54 404.92 575.03 403.03 572.45 401.24 C 569.87 399.44 567.20 397.72 564.47 396.10 C 561.75 394.48 558.94 392.94 556.08 391.51 C 553.22 390.07 550.29 388.73 547.30 387.49 C 544.32 386.25 541.27 385.10 538.18 384.07 C 535.09 383.03 531.94 382.10 528.75 381.28 C 525.57 380.46 522.33 379.75 519.06 379.16 C 515.80 378.56 512.49 378.08 509.17 377.71 C 505.84 377.35 502.48 377.10 499.10 376.97 C 495.73 376.84 492.33 376.82 488.93 376.94 C 485.52 377.05 482.10 377.28 478.68 377.63 C 475.27 377.99 471.84 378.47 468.43 379.07 C 465.02 379.67 461.61 380.39 458.22 381.24 C 454.83 382.09 451.45 383.06 448.10 384.16 C 444.76 385.25 441.43 386.47 438.14 387.81 C 434.85 389.15 431.59 390.62 428.37 392.20 C 425.16 393.78 421.98 395.49 418.87 397.31 C 415.75 399.13 412.67 401.07 409.67 403.12 C 406.66 405.17 403.71 407.34 400.83 409.62 C 397.96 411.90 395.14 414.29 392.41 416.79 C 389.68 419.28 387.02 421.89 384.45 424.59 C 381.89 427.30 379.40 430.11 377.01 433.01 C 374.62 435.91 372.31 438.91 370.12 442.00 C 367.92 445.08 365.82 448.27 363.83 451.52 C 361.84 454.78 359.95 458.13 358.19 461.55 C 356.42 464.97 354.76 468.47 353.22 472.03 C 351.69 475.59 350.27 479.22 348.98 482.91 C 347.69 486.60 346.52 490.36 345.48 494.15 C 344.45 497.95 343.54 501.81 342.76 505.70 C 341.99 509.59 341.35 513.54 340.85 517.50 C 340.35 521.47 339.99 525.48 339.77 529.50 C 339.55 533.52 339.46 537.57 339.52 541.63 C 339.59 545.69 339.79 549.77 340.14 553.84 C 340.49 557.91 340.98 562.00 341.62 566.07 C 342.26 570.14 343.05 574.21 343.98 578.25 C 344.91 582.29 345.99 586.33 347.21 590.33 C 348.43 594.32 349.79 598.30 351.30 602.23 C 352.81 606.16 354.47 610.06 356.26 613.91 C 358.06 617.75 359.99 621.55 362.07 625.28 C 364.14 629.02 366.36 632.70 368.71 636.31 C 371.05 639.91 373.54 643.46 376.15 646.91 C 378.76 650.37 381.51 653.75 384.38 657.04 C 387.25 660.33 390.25 663.54 393.36 666.64 C 396.48 669.74 399.72 672.75 403.06 675.64 C 406.41 678.54 409.88 681.34 413.44 684.01 C 417.01 686.68 420.69 689.25 424.46 691.68 C 428.23 694.11 432.11 696.43 436.07 698.61 C 440.03 700.79 444.08 702.84 448.21 704.75 C 452.34 706.66 456.56 708.44 460.84 710.07 C 465.13 711.69 469.49 713.18 473.91 714.52 C 478.32 715.85 482.81 717.04 487.34 718.07 C 491.87 719.09 496.46 719.97 501.08 720.69 C 505.70 721.40 510.38 721.96 515.07 722.35 A 53.82 53.82 0 0 1 515.07 829.99 A 310.00 310.00 0 0 1 202.00 520.00 C 202.00 408.00 238.00 306.00 282.00 232.00 C 298.00 206.00 326.00 202.00 348.00 218.00 C 400.00 254.00 448.00 272.00 512.00 272.00 Z";

export const MIAOMO_TAIL_EXACT =
  "M 515.07 722.35 C 519.76 722.75 524.49 722.98 529.23 723.05 C 533.97 723.11 538.74 723.01 543.50 722.75 C 548.27 722.48 553.05 722.05 557.82 721.44 C 562.58 720.84 567.51 720.00 572.10 719.13 C 576.68 718.26 581.01 717.22 585.33 716.22 C 589.65 715.21 593.78 714.16 598.01 713.10 C 602.25 712.04 606.43 710.95 610.72 709.84 C 615.01 708.73 619.31 707.61 623.77 706.44 C 628.22 705.27 632.74 704.09 637.44 702.84 C 642.15 701.59 646.96 700.31 651.99 698.93 C 657.02 697.56 665.02 695.31 667.62 694.59 C 717.49 680.73 756.91 716.97 718.27 751.41 A 310.00 310.00 0 0 1 515.07 829.99 A 53.82 53.82 0 0 1 515.07 722.35 Z";

export const MIAOMO_TAIL_EXT =
  "M 515.07 722.35 C 519.76 722.75 524.49 722.98 529.23 723.05 C 533.97 723.11 538.74 723.01 543.50 722.75 C 548.27 722.48 553.05 722.05 557.82 721.44 C 562.58 720.84 567.51 720.00 572.10 719.13 C 576.68 718.26 581.01 717.22 585.33 716.22 C 589.65 715.21 593.78 714.16 598.01 713.10 C 602.25 712.04 606.43 710.95 610.72 709.84 C 615.01 708.73 619.31 707.61 623.77 706.44 C 628.22 705.27 632.74 704.09 637.44 702.84 C 642.15 701.59 646.96 700.31 651.99 698.93 C 657.02 697.56 665.02 695.31 667.62 694.59 C 760.00 676.00 880.00 658.00 956.00 634.00 C 998.00 621.00 1022.00 664.00 986.00 698.00 C 902.00 776.00 715.00 830.00 515.07 829.99 A 53.82 53.82 0 0 1 515.07 722.35 Z";

/** 精修蓬松有机云泡（viewBox 0 0 296 106，1:1 零拉伸：三枚柔和云穹 + 饱满枕底，无土豆凹凸感） */
export const ORGANIC_CLOUD_PATH =
  "M 54 92 C 26 92, 10 77, 10 56 C 10 36, 26 22, 52 24 C 68 10, 102 6, 134 14 C 158 6, 198 8, 224 22 C 254 20, 282 34, 284 56 C 286 78, 268 92, 240 92 C 204 96, 94 96, 54 92 Z";

/** 精修圆润手作毛线吊牌（viewBox 0 0 296 96，1:1 零拉伸：饱满圆弧端 + 柔和圆角，彻底告别尖头鱼雷感） */
export const ORGANIC_HANGTAG_PATH =
  "M 42 8 H 242 C 268 8, 288 26, 288 48 C 288 70, 268 88, 242 88 H 42 C 22 88, 8 72, 8 48 C 8 24, 22 8, 42 8 Z";

/** 透明背景 Codex 纯矢量徽标（对齐 v5 设计稿，剔除 codex-color.svg 自带的白色圆角方块底） */
const CODEX_GLYPH_PATH =
  "M9.064 3.344a4.578 4.578 0 012.285-.312c1 .115 1.891.54 2.673 1.275.01.01.024.017.037.021a.09.09 0 00.043 0 4.55 4.55 0 013.046.275l.047.022.116.057a4.581 4.581 0 012.188 2.399c.209.51.313 1.041.315 1.595a4.24 4.24 0 01-.134 1.223.123.123 0 00.03.115c.594.607.988 1.33 1.183 2.17.289 1.425-.007 2.71-.887 3.854l-.136.166a4.548 4.548 0 01-2.201 1.388.123.123 0 00-.081.076c-.191.551-.383 1.023-.74 1.494-.9 1.187-2.222 1.846-3.711 1.838-1.187-.006-2.239-.44-3.157-1.302a.107.107 0 00-.105-.024c-.388.125-.78.143-1.204.138a4.441 4.441 0 01-1.945-.466 4.544 4.544 0 01-1.61-1.335c-.152-.202-.303-.392-.414-.617a5.81 5.81 0 01-.37-.961 4.582 4.582 0 01-.014-2.298.124.124 0 00.006-.056.085.085 0 00-.027-.048 4.467 4.467 0 01-1.034-1.651 3.896 3.896 0 01-.251-1.192 5.189 5.189 0 01.141-1.6c.337-1.112.982-1.985 1.933-2.618.212-.141.413-.251.601-.33.215-.089.43-.164.646-.227a.098.098 0 00.065-.066 4.51 4.51 0 01.829-1.615 4.535 4.535 0 011.837-1.388zm3.482 10.565a.637.637 0 000 1.272h3.636a.637.637 0 100-1.272h-3.636zM8.462 9.23a.637.637 0 00-1.106.631l1.272 2.224-1.266 2.136a.636.636 0 101.095.649l1.454-2.455a.636.636 0 00.005-.64L8.462 9.23z";

export function MiaomoPawGlyph() {
  return (
    <g fill="currentColor">
      <ellipse cx="4" cy="10" rx="2.6" ry="3.7" transform="rotate(-25 4 10)" />
      <ellipse cx="9.2" cy="5.4" rx="2.7" ry="3.9" transform="rotate(-9 9.2 5.4)" />
      <ellipse cx="15.7" cy="5.4" rx="2.7" ry="3.9" transform="rotate(9 15.7 5.4)" />
      <ellipse cx="21" cy="10" rx="2.6" ry="3.7" transform="rotate(25 21 10)" />
      <path d="M5 19C5 16 9 11 12.5 11S20 16 20 19C20 25 15 22 12.5 22S5 25 5 19Z" />
    </g>
  );
}

function AgentGlyphInBall({
  engine,
  radius,
  isDark,
  codexGradId,
}: {
  engine: string;
  radius: number;
  isDark: boolean;
  codexGradId: string;
}) {
  const key = (engine || "").toLowerCase().replace(/^bot:/, "");

  // Codex 使用纯前景矢量徽标，彻底杜绝深/浅毛线球内出现白色方块底块
  if (key === "codex") {
    const scale = (radius * 1.44) / 24;
    const shift = -12 * scale;
    return (
      <g transform={`translate(${shift.toFixed(1)} ${shift.toFixed(1)}) scale(${scale.toFixed(3)})`}>
        <path d={CODEX_GLYPH_PATH} fill={`url(#${codexGradId})`} />
      </g>
    );
  }

  const mark = AGENT_MARK_MAP[key];
  const src = mark ? AGENT_ASSETS[`../assets/agents/${mark}.svg`] : undefined;
  const iconBox = radius * 1.24;
  const offset = -iconBox / 2;

  if (src) {
    const isColor = mark.endsWith("-color");
    return (
      <image
        href={src}
        x={offset}
        y={offset}
        width={iconBox}
        height={iconBox}
        preserveAspectRatio="xMidYMid meet"
        style={!isColor && isDark ? { filter: "invert(1) brightness(1.1)" } : undefined}
      />
    );
  }
  const initial = (key[0] || "A").toUpperCase();
  return (
    <text
      x="0"
      y={radius * 0.32}
      textAnchor="middle"
      fontSize={radius * 0.92}
      fontWeight="700"
      className="wgt-agent-fallback"
    >
      {initial}
    </text>
  );
}

export function YarnBallGlyph({
  dashed = false,
  task,
  radius,
  hovered,
  isDark,
  sphereGradId,
  codexGradId,
}: {
  /** 尚未开始的棒：虚线外圈、无织纹 */
  dashed?: boolean;
  task: WidgetTaskItem;
  radius: number;
  hovered: boolean;
  isDark: boolean;
  sphereGradId: string;
  codexGradId: string;
}) {
  const toneClass = yarnToneClassFor(task.engine, task.status);
  const hasProgress =
    task.status === "running" &&
    task.progress_total != null &&
    task.progress_total > 0 &&
    task.progress_done != null;
  const ringR = radius + 24;
  const ringCirc = 2 * Math.PI * ringR;
  const progressRatio = hasProgress
    ? Math.max(0.06, Math.min(1, (task.progress_done ?? 0) / Math.max(1, task.progress_total ?? 1)))
    : 0;
  const badgePos = Math.round(radius * 0.78);
  const isFailed = task.status === "failed";
  const isAttention = task.status === "attention";
  const isUnread = task.status === "unread";

  if (dashed) return (
    <g className={`jball-spin ${toneClass}${hovered ? " is-hov-pop" : ""}`}>
      <circle cx="0" cy="0" r={radius} fill={`url(#${sphereGradId})`} className={isAttention ? "yarn-att-dash" : "relay-idle-ring"} strokeWidth="13" strokeDasharray="34 22" />
      <g opacity={isAttention ? 1 : 0.6}><AgentGlyphInBall engine={task.engine} radius={radius} isDark={isDark} codexGradId={codexGradId} /></g>
    </g>
  );

  return (
    <g className={`jball-spin ${toneClass}${hovered ? " is-hov-pop" : ""}`}>
      {/* 运行中计划进度细弧 */}
      {hasProgress && (
        <>
          <circle cx="0" cy="0" r={ringR} fill="none" className="yarn-ring-track" strokeWidth="13" />
          <circle
            cx="0"
            cy="0"
            r={ringR}
            fill="none"
            className="yarn-ring-fill"
            strokeWidth="13"
            strokeLinecap="round"
            strokeDasharray={`${(ringCirc * progressRatio).toFixed(1)} ${ringCirc.toFixed(1)}`}
            transform="rotate(-90)"
          />
        </>
      )}

      {/* 待审批暖琥珀警示光晕与虚线环 */}
      {isAttention && (
        <>
          <circle cx="0" cy="0" r={radius + 50} className="yarn-att-glow" opacity="0.16" />
          <circle
            cx="0"
            cy="0"
            r={radius + 28}
            fill="none"
            className="yarn-att-dash"
            strokeWidth="14"
            strokeDasharray="42 24"
            opacity="0.94"
          />
        </>
      )}

      {/* 悬停柔光外环 */}
      {hovered && (
        <circle cx="0" cy="0" r={radius + 34} fill="none" className="yarn-ball-stroke" strokeWidth="13" opacity="0.34" />
      )}

      {/* 俏皮毛线短尾 / 失败散落红线 */}
      {isFailed ? (
        <path
          d={`M ${-radius * 0.92} ${radius * 0.70} C ${-radius * 1.45} ${radius * 1.12} ${-radius * 2.02} ${radius * 0.86} ${-radius * 2.58} ${radius * 1.06}`}
          fill="none"
          className="yarn-fail-thread"
          strokeWidth="15"
          strokeLinecap="round"
          opacity="0.88"
        />
      ) : (
        <path
          d={`M ${radius * 0.87} ${radius * 0.50} C ${radius * 1.25} ${radius * 0.72} ${radius * 1.46} ${radius * 0.32} ${radius * 1.71} ${radius * 0.48}`}
          fill="none"
          className="yarn-ball-stroke"
          strokeWidth="14"
          strokeLinecap="round"
          opacity="0.82"
        />
      )}

      {/* 毛线球陶瓷立体主体与织纹（内联渐变，macOS WKWebView 零丢层） */}
      <circle
        cx="0"
        cy="0"
        r={radius}
        fill={`url(#${sphereGradId})`}
        className="yarn-ball-stroke"
        strokeWidth="15"
      />
      <path
        d={`M ${-radius * 0.85} ${-radius * 0.32} Q 0 ${-radius * 0.90} ${radius * 0.85} ${-radius * 0.26}`}
        fill="none"
        className="yarn-ball-stroke"
        strokeWidth="9"
        strokeLinecap="round"
        opacity="0.32"
      />
      <path
        d={`M ${-radius * 0.82} ${radius * 0.36} Q 0 ${radius * 0.90} ${radius * 0.82} ${radius * 0.30}`}
        fill="none"
        className="yarn-ball-stroke"
        strokeWidth="9"
        strokeLinecap="round"
        opacity="0.32"
      />
      <path
        d={`M ${-radius * 0.46} ${-radius * 0.84} Q ${-radius * 0.88} 0 ${-radius * 0.42} ${radius * 0.84}`}
        fill="none"
        className="yarn-ball-stroke"
        strokeWidth="8"
        strokeLinecap="round"
        opacity="0.22"
      />

      {/* 官方 Agent 图标 */}
      <AgentGlyphInBall engine={task.engine} radius={radius} isDark={isDark} codexGradId={codexGradId} />

      {/* 状态提醒珠（待审批琥珀 / 失败红 / 刚完成未读品牌蓝——严禁亮绿灯） */}
      {(isAttention || isFailed || isUnread) && (
        <>
          <circle cx={badgePos} cy={-badgePos} r="40" className="badge-cutout" />
          <circle
            cx={badgePos}
            cy={-badgePos}
            r="27"
            className={isAttention ? "badge-dot-att" : isFailed ? "badge-dot-fail" : "badge-dot-unread"}
          />
        </>
      )}
    </g>
  );
}

interface CatStageProps {
  scene: WidgetScene;
  size: WidgetSize;
  side: PopoverSide;
  paused: boolean;
  hidden: boolean;
  reducedMotion: boolean;
  isDark: boolean;
  hoveredKey: string | null;
  catHovered: boolean;
  onHoverBall: (key: string, el: SVGGElement) => void;
  onLeaveBall: () => void;
  onClickBall: (taskId: string) => void;
  onHoverCat: (el: SVGGElement) => void;
  onLeaveCat: () => void;
  onCatMouseDown: (e: ReactMouseEvent<SVGGElement>) => void;
  onCatClick: () => void;
  onContextMenu: (e: ReactMouseEvent) => void;
}

/** 对齐 v5 设计稿的 1/2/3 球清晰定格与参考位置（首球在高位右上方，牵引线绝不穿猫脸） */
const STATIC_JUGGLE_POSITIONS: Record<number, { x: number; y: number; rot: number }[]> = {
  1: [{ x: 978, y: 292, rot: 8 }],
  2: [
    { x: 912, y: 422, rot: -4.5 },
    { x: 1122, y: 192, rot: 8 },
  ],
  3: [
    { x: 868, y: 132, rot: 11 },
    { x: 1122, y: 192, rot: 8 },
    { x: 932, y: 438, rot: -5 },
  ],
};

/**
 * 雕塑蜷猫（原版蜷云圆润低卧比例）+ 尾尖多球空中抛接 + 空闲 Hover 轻反馈（抬头/摆尾）舞台。
 */
export function CatStage({
  scene,
  size,
  side,
  paused,
  hidden,
  reducedMotion,
  isDark,
  hoveredKey,
  catHovered,
  onHoverBall,
  onLeaveBall,
  onClickBall,
  onHoverCat,
  onLeaveCat,
  onCatMouseDown,
  onCatClick,
  onContextMenu,
}: CatStageProps) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const catGradId = `${uid}-cat-${isDark ? "dark" : "light"}`;
  const sphereGradId = `${uid}-sph-${isDark ? "dark" : "light"}`;
  const codexGradId = `${uid}-codex`;

  const m = WIDGET_STAGE_METRICS[size];
  const juggleCount = scene.juggleBalls.length;
  const shouldAnimate = scene.animate && !reducedMotion && !hidden;
  const isQuiet = !scene.animate;
  const isIdleHover = scene.mode === "idle" && catHovered && !hidden;

  const tailAnimClass = shouldAnimate
    ? scene.relay
      ? "anim-tail-relay"
      : juggleCount >= 3
      ? "anim-tail-n3"
      : juggleCount === 2
        ? "anim-tail-n2"
        : "anim-tail-n1"
    : "";

  const usesExactTail = (scene.mode === "idle" && !isIdleHover) || scene.mode === "unread_only";
  const staticTailRotate =
    scene.relay ? 0 : scene.mode === "attention_only" || scene.mode === "quiet_mixed"
      ? -8
      : scene.mode === "failed_only"
        ? 6
        : juggleCount >= 2
          ? -12
          : 3;
  const bodyShiftX =
    scene.mode === "idle"
      ? 144
      : scene.mode === "unread_only" || scene.mode === "failed_only"
        ? side === "left"
          ? 148
          : 20
        : 0;

  // 严格保持 Miaomo 蜷云官方原版 1:1 比例（绝不做 X/Y 非等比拉伸，内螺旋与底部圆弧 100% 忠于品牌与 v5 设计稿）
  const catProportionTransform = bodyShiftX ? `translate(${bodyShiftX} 0)` : undefined;

  // 接力要横排三个棒位，猫按左下角收小一圈让出位置
  const relayPose = scene.relay ? "translate(183 830) scale(0.84) translate(-183 -830)" : undefined;

  const renderTail = () => {
    if (isIdleHover) {
      return (
        <g
          className={reducedMotion ? "" : "anim-tail-idle"}
          style={{ transformOrigin: "515.07px 776.17px" }}
          transform={reducedMotion ? "rotate(-8 515.07 776.17)" : undefined}
        >
          <path d={MIAOMO_TAIL_EXT} />
        </g>
      );
    }
    if (usesExactTail) {
      return <path d={MIAOMO_TAIL_EXACT} />;
    }
    if (shouldAnimate) {
      return (
        <g className={tailAnimClass} style={{ transformOrigin: "515.07px 776.17px" }}>
          <path d={MIAOMO_TAIL_EXT} />
        </g>
      );
    }
    return (
      <g transform={`rotate(${staticTailRotate} 515.07 776.17)`}>
        <path d={MIAOMO_TAIL_EXT} />
      </g>
    );
  };

  // 待审批球在 1~2 运行球时悬于 v5 右上黄金位 (868, 126)，3 运行球时悬于右耳斜上 (680, 74) 绝不压猫脸
  const attentionTransform =
    juggleCount === 0
      ? "translate(972 436)"
      : juggleCount >= 3
        ? "translate(672 80)"
        : "translate(868 126)";

  return (
    <div
      className={`wgt-stage side-${side}${isQuiet ? " st-quiet" : " st-circus"}${paused ? " is-paused" : ""}${isIdleHover ? " is-idle-hov" : ""}${hidden ? " is-hidden" : ""}`}
      data-testid="widget-cat-stage"
      data-mode={scene.mode}
      data-animate={shouldAnimate ? "true" : "false"}
      data-idle-hover={isIdleHover ? "true" : "false"}
      onContextMenu={onContextMenu}
    >
      <svg
        className="wgt-sc-cat"
        viewBox="130 -35 1160 935"
        width={m.svgW}
        height={m.svgH}
        aria-label="Miaomo 桌面状态小组件"
      >
        {/* 所有渐变全部内联在同一可见 SVG 内，严格对齐 v5 雕塑渐变并在 macOS WKWebView 与 Windows WebView2 100% 精准着色 */}
        <defs>
          <linearGradient id={catGradId} x1="200" y1="180" x2="820" y2="830" gradientUnits="userSpaceOnUse">
            <stop offset="0" className={isDark ? "wgt-cat-d0" : "wgt-cat-l0"} />
            <stop offset="0.5" className={isDark ? "wgt-cat-d1" : "wgt-cat-l1"} />
            <stop offset="1" className={isDark ? "wgt-cat-d2" : "wgt-cat-l2"} />
          </linearGradient>
          <radialGradient id={sphereGradId} cx="35%" cy="30%" r="70%">
            <stop offset="0" className={isDark ? "wgt-sph-d0" : "wgt-sph-l0"} />
            <stop offset="0.76" className={isDark ? "wgt-sph-d1" : "wgt-sph-l1"} />
            <stop offset="1" className={isDark ? "wgt-sph-d2" : "wgt-sph-l2"} />
          </radialGradient>
          <linearGradient id={codexGradId} x1="12" x2="12" y1="3" y2="21" gradientUnits="userSpaceOnUse">
            <stop offset="0" className="wgt-codex-0" />
            <stop offset="0.5" className="wgt-codex-1" />
            <stop offset="1" className="wgt-codex-2" />
          </linearGradient>
        </defs>

        <ellipse
          cx={512 + bodyShiftX}
          cy="854"
          rx={scene.mode === "idle" ? 280 : 286}
          ry="24"
          transform={relayPose}
          className="cat-floor-shadow"
        />

        {/* 多球抛接轨迹细弧（仅 2+ 球抛接时显示） */}
        {juggleCount >= 2 && (
          <path
            className="juggle-trail"
            d="M 976 516 C 780 374, 766 130, 926 116 C 1108 102, 1154 330, 976 516 Z"
          />
        )}

        {/* 雕塑蜷猫（柔和微护边 + 品牌原色立体主体；空闲 Hover 时轻抬头 + 尾尖轻摆） */}
        <g
          className="wgt-cat-body-hit"
          transform={relayPose}
          data-testid="widget-cat-body"
          onMouseEnter={(e) => onHoverCat(e.currentTarget)}
          onMouseLeave={onLeaveCat}
          onMouseDown={onCatMouseDown}
          onClick={onCatClick}
        >
          <g className={`wgt-cat-pose${isIdleHover ? " is-perked" : catHovered ? " is-nudged" : ""}`}>
            <g className="cat-halo" transform={catProportionTransform}>
              <path d={MIAOMO_BODY_PATH} />
              {renderTail()}
            </g>
            <g fill={`url(#${catGradId})`} transform={catProportionTransform}>
              <path d={MIAOMO_BODY_PATH} />
              {renderTail()}
            </g>
          </g>
        </g>

        {/* 全部空闲：两枚淡爪印，平时 0 FPS 零耗电，Hover 时微亮呼应 */}
        {scene.mode === "idle" && (
          <>
            <g
              className={`idle-paws${isIdleHover ? " is-awake" : ""}`}
              transform="translate(1038 742) rotate(18) scale(2.6)"
              opacity={isIdleHover ? 0.56 : 0.30}
            >
              <MiaomoPawGlyph />
            </g>
            <g
              className={`idle-paws${isIdleHover ? " is-awake" : ""}`}
              transform="translate(1118 694) rotate(32) scale(2.05)"
              opacity={isIdleHover ? 0.38 : 0.18}
            >
              <MiaomoPawGlyph />
            </g>
          </>
        )}

        {/* 刚完成未读单态：蜷猫收球 + 两枚淡爪印，0 FPS */}
        {scene.mode === "unread_only" && (
          <>
            <g
              className="done-paws"
              transform={side === "left" ? "translate(1032 456) rotate(14) scale(2.4)" : "translate(946 440) rotate(-14) scale(2.5)"}
              opacity="0.40"
            >
              <MiaomoPawGlyph />
            </g>
            <g
              className="done-paws"
              transform={side === "left" ? "translate(1106 398) rotate(28) scale(1.9)" : "translate(1024 382) rotate(12) scale(2.0)"}
              opacity="0.24"
            >
              <MiaomoPawGlyph />
            </g>
          </>
        )}

        {scene.relay && (
          <RelayStage task={scene.relay} animate={shouldAnimate} isDark={isDark} sphereGradId={sphereGradId} codexGradId={codexGradId} hoveredKey={hoveredKey}
            onHover={onHoverBall} onLeave={onLeaveBall} onClick={onClickBall} />
        )}

        {/* 1 / 2 / 3 颗运行中毛线球：嵌套 CSS translateX ⊕ translateY 60fps 物理抛接 */}
        {scene.juggleBalls.map((task, idx) => {
          const radius = juggleCount === 1 ? 122 : 112;
          const isHov = hoveredKey === task.id;
          if (!shouldAnimate) {
            const pos = STATIC_JUGGLE_POSITIONS[juggleCount]?.[idx] ?? { x: 978, y: 292, rot: 0 };
            return (
              <g
                key={task.id}
                className="jball-hit"
                data-testid={`widget-ball-${task.id}`}
                data-status={task.status}
                transform={`translate(${pos.x} ${pos.y}) rotate(${pos.rot})`}
                onMouseEnter={(e) => onHoverBall(task.id, e.currentTarget)}
                onMouseLeave={onLeaveBall}
                onClick={(e) => {
                  e.stopPropagation();
                  onClickBall(task.id);
                }}
              >
                <YarnBallGlyph
                  task={task}
                  radius={radius}
                  hovered={isHov}
                  isDark={isDark}
                  sphereGradId={sphereGradId}
                  codexGradId={codexGradId}
                />
              </g>
            );
          }

          if (juggleCount === 1) {
            // 当同时存在待审批高悬球 (868, 126) 时，单运行球略右移至 (1068, 512) 避免重叠
            const soloX = scene.attentionBall ? 1072 : 978;
            return (
              <g
                key={task.id}
                className="jball-hit"
                data-testid={`widget-ball-${task.id}`}
                data-status={task.status}
                onMouseEnter={(e) => onHoverBall(task.id, e.currentTarget)}
                onMouseLeave={onLeaveBall}
                onClick={(e) => {
                  e.stopPropagation();
                  onClickBall(task.id);
                }}
              >
                <g className="juggle-1-y" style={{ animationDelay: "-0.72s" }}>
                  <g transform={`translate(${soloX} 512)`}>
                    <YarnBallGlyph
                      task={task}
                      radius={radius}
                      hovered={isHov}
                      isDark={isDark}
                      sphereGradId={sphereGradId}
                      codexGradId={codexGradId}
                    />
                  </g>
                </g>
              </g>
            );
          }

          // 相位编排对齐 v5：3 球时首球在高位左弧 (868, 132)；2 球伴随待审批球时避开 (868, 126) 让位给审批球，三球呈干净三角零遮挡
          const delaySec =
            juggleCount === 2
              ? scene.attentionBall
                ? -0.14 - idx * 1.48
                : -0.96 - idx * 1.05
              : -0.96 - idx * 0.80;
          const xCls = juggleCount === 2 ? "juggle-2-x" : "juggle-3-x";
          const yCls = juggleCount === 2 ? "juggle-2-y" : "juggle-3-y";
          return (
            <g
              key={task.id}
              className="jball-hit"
              data-testid={`widget-ball-${task.id}`}
              data-status={task.status}
              onMouseEnter={(e) => onHoverBall(task.id, e.currentTarget)}
              onMouseLeave={onLeaveBall}
              onClick={(e) => {
                e.stopPropagation();
                onClickBall(task.id);
              }}
            >
              <g className={xCls} style={{ animationDelay: `${delaySec.toFixed(2)}s` }}>
                <g className={yCls} style={{ animationDelay: `${delaySec.toFixed(2)}s` }}>
                  <g transform="translate(976 516)">
                    <YarnBallGlyph
                      task={task}
                      radius={radius}
                      hovered={isHov}
                      isDark={isDark}
                      sphereGradId={sphereGradId}
                      codexGradId={codexGradId}
                    />
                  </g>
                </g>
              </g>
            </g>
          );
        })}

        {/* 待审批毛球：混合态悬于右上方高位（对齐 v5），单态由尾尖稳托 */}
        {scene.attentionBall && (
          <g
            key={scene.attentionBall.id}
            className="jball-hit"
            data-testid={`widget-ball-${scene.attentionBall.id}`}
            data-status="attention"
            transform={scene.relay ? "translate(596 72)" : attentionTransform}
            onMouseEnter={(e) => onHoverBall(scene.attentionBall!.id, e.currentTarget)}
            onMouseLeave={onLeaveBall}
            onClick={(e) => {
              e.stopPropagation();
              onClickBall(scene.attentionBall!.id);
            }}
          >
            <YarnBallGlyph
              task={scene.attentionBall}
              radius={juggleCount > 0 || scene.relay ? 108 : 122}
              hovered={hoveredKey === scene.attentionBall.id}
              isDark={isDark}
              sphereGradId={sphereGradId}
              codexGradId={codexGradId}
            />
          </g>
        )}

        {/* 失败毛球：混合态滚落右脚旁；单态落于靠浮窗侧猫脚边，毛线直连不穿猫身 */}
        {scene.failedBall && (
          <g
            key={scene.failedBall.id}
            className="jball-hit"
            data-testid={`widget-ball-${scene.failedBall.id}`}
            data-status="failed"
            transform={
              juggleCount > 0 || scene.relay || scene.attentionBall
                ? "translate(1152 746) rotate(-18)"
                : side === "left"
                  ? "translate(304 680) rotate(-14)"
                  : "translate(1042 706) rotate(-20)"
            }
            onMouseEnter={(e) => onHoverBall(scene.failedBall!.id, e.currentTarget)}
            onMouseLeave={onLeaveBall}
            onClick={(e) => {
              e.stopPropagation();
              onClickBall(scene.failedBall!.id);
            }}
          >
            <YarnBallGlyph
              task={scene.failedBall}
              radius={juggleCount > 0 || scene.relay || scene.attentionBall ? 96 : 112}
              hovered={hoveredKey === scene.failedBall.id}
              isDark={isDark}
              sphereGradId={sphereGradId}
              codexGradId={codexGradId}
            />
          </g>
        )}

        {/* 刚完成未读毛球：品牌蓝珠（单态落于靠浮窗侧脚旁，牵引线短而自然绝不穿猫脸） */}
        {scene.unreadBall && (
          <g
            key={scene.unreadBall.id}
            className="jball-hit"
            data-testid={`widget-ball-${scene.unreadBall.id}`}
            data-status="unread"
            transform={
              juggleCount > 0 || scene.relay
                ? "translate(1152 746)"
                : side === "left"
                  ? "translate(304 674)"
                  : "translate(972 696)"
            }
            onMouseEnter={(e) => onHoverBall(scene.unreadBall!.id, e.currentTarget)}
            onMouseLeave={onLeaveBall}
            onClick={(e) => {
              e.stopPropagation();
              onClickBall(scene.unreadBall!.id);
            }}
          >
            <YarnBallGlyph
              task={scene.unreadBall}
              radius={juggleCount > 0 || scene.relay ? 94 : 112}
              hovered={hoveredKey === scene.unreadBall.id}
              isDark={isDark}
              sphereGradId={sphereGradId}
              codexGradId={codexGradId}
            />
          </g>
        )}

        {/* 5+ 溢出结球 (+N) */}
        {scene.overflowTasks.length > 0 && (
          <g
            className="jball-hit"
            data-testid="widget-ball-overflow"
            transform={scene.failedBall || scene.unreadBall ? "translate(322 764)" : "translate(1152 732)"}
            onMouseEnter={(e) => onHoverBall("__overflow__", e.currentTarget)}
            onMouseLeave={onLeaveBall}
            onClick={(e) => {
              e.stopPropagation();
              const first = scene.overflowTasks[0];
              if (first) onClickBall(first.id);
            }}
          >
            <g className={`jball-spin wgt-tone-default${hoveredKey === "__overflow__" ? " is-hov-pop" : ""}`}>
              <circle
                cx="0"
                cy="0"
                r="78"
                fill={`url(#${sphereGradId})`}
                className="yarn-overflow-ring"
                strokeWidth="15"
              />
              <text
                x="0"
                y="24"
                textAnchor="middle"
                fontSize="68"
                fontWeight="700"
                className="yarn-overflow-num"
              >
                +{scene.overflowTasks.length}
              </text>
            </g>
          </g>
        )}
      </svg>
    </div>
  );
}
