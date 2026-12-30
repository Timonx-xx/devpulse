import { createContext, useContext } from "react";

export interface Pane {
  slotId: string | null;
  /** 主区内的窗格数；1 表示未分屏 */
  count: number;
  focused: boolean;
  /** 左上角的窗格，负责承载展开左栏等窗口级按钮 */
  primary: boolean;
  maximized: boolean;
}

const SOLO: Pane = { slotId: null, count: 1, focused: true, primary: true, maximized: false };
export const PaneContext = createContext<Pane>(SOLO);
/** 当前页面所在的窗格。未分屏时各字段取默认值，页面无需区分。 */
export const usePane = () => useContext(PaneContext);
