/**
 * 新任务页设计画布等比缩放计算：
 * 以固定设计基准（1280×810 主内容区，内容组基准宽 720px）为参照，
 * 按容器当前宽高取统一缩放系数 s = min(W / BASE_W, H / BASE_H)，
 * 保证 1080p / 1440p / 4K 及窗口缩放下内容组位置、宽占比、间距与字号比例一致；
 * 极小或半屏窄窗保可用缩放下限，必要时收窄逻辑宽度并由外层纵向滚动。
 */
export const NEW_TASK_CANVAS = {
  baseWidth: 1280,
  baseHeight: 810,
  stageWidth: 720,
  minScale: 0.85,
  maxScale: 3.0,
  edgePadX: 16,
  minStageWidth: 320,
  narrowStageThreshold: 580,
} as const;

export interface NewTaskCanvasLayout {
  scale: number;
  stageWidth: number;
  scaledWidth: number;
  narrow: boolean;
  clampedMin: boolean;
}

export function computeNewTaskCanvasLayout(viewportWidth: number, viewportHeight: number): NewTaskCanvasLayout {
  const {
    baseWidth,
    baseHeight,
    stageWidth: baseStageW,
    minScale,
    maxScale,
    edgePadX,
    minStageWidth,
    narrowStageThreshold,
  } = NEW_TASK_CANVAS;

  if (!Number.isFinite(viewportWidth) || !Number.isFinite(viewportHeight) || viewportWidth <= 0 || viewportHeight <= 0) {
    return { scale: 1, stageWidth: baseStageW, scaledWidth: baseStageW, narrow: false, clampedMin: false };
  }

  const rawScale = Math.min(viewportWidth / baseWidth, viewportHeight / baseHeight);
  const clampedMin = rawScale < minScale;
  const scale = Math.round(Math.min(maxScale, Math.max(minScale, rawScale)) * 10000) / 10000;
  const availableW = Math.max(minStageWidth * scale, viewportWidth - edgePadX * 2);
  const maxLogicalStageW = Math.floor(availableW / scale);
  const stageWidth = Math.max(minStageWidth, Math.min(baseStageW, maxLogicalStageW));
  const scaledWidth = Math.round(stageWidth * scale * 100) / 100;

  return {
    scale,
    stageWidth,
    scaledWidth,
    narrow: stageWidth < narrowStageThreshold,
    clampedMin,
  };
}
