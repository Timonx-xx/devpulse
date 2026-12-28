import type { ReactNode } from "react";
import { Icon } from "./Icon";

/** 「还差 1 步」：收起向导后在业务入口提示，点击直接回到缺的那一步。 */
export function FeishuGapCard({ step, onContinue, children }: { step: string; onContinue: () => void; children?: ReactNode }) {
  return (
    <div className="banner info fw-gap" data-testid="feishu-gap-card">
      <Icon name="link" size={15} />
      <span className="banner-t">飞书接入还差 1 步：<b>{step}</b></span>
      {children}
      <button type="button" className="btn small primary" onClick={onContinue}>继续完成 →</button>
    </div>
  );
}
