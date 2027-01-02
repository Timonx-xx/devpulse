/**
 * GitHub 私有仓多设备同步入口总开关（仅代码级开关，不在设置页或任何 UI 入口开放）。
 * 为 false 时隐藏设置导航「多设备同步」、侧栏同步异常入口与任务详情「多设备同步设置」跳转入口，
 * 底层同步引擎、API、存储与 SyncSection 组件代码完整保留，便于后续重新设计。
 */
export const MULTI_DEVICE_SYNC_ENABLED = false;
