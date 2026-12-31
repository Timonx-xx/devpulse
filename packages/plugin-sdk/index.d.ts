export declare const PLUGIN_API_VERSION: "1.0";

export interface InitializeParams {
  plugin_api_version: string;
  slug: string;
  data_dir: string;
  config: Record<string, unknown>;
}

export interface InitializeResult {
  protocol_version: string;
  capabilities: string[];
}

export interface ChannelIntakePayload {
  channel_id: string;
  external_ref: string;
  title: string;
  body?: string;
  sender_external_id?: string | null;
  sender_name?: string | null;
  project_hint?: string | null;
  assignee_hint?: string | null;
  auto_dispatch_agent?: string | null;
  source_url?: string | null;
}

export interface ChannelCardActionPayload {
  channel_id: string;
  capsule_id?: string | null;
  external_ref?: string | null;
  action: "cancel" | "stop" | "claim" | string;
  actor_external_id?: string | null;
  actor_user_id?: string | null;
}

export interface OutboundCardPayload {
  channel_id: string;
  card_id?: string | null;
  status: string;
  title: string;
  summary: string;
}

export interface ChannelProvider {
  normalizeIntake?(raw: Record<string, unknown>, host: PluginHostContext): Promise<ChannelIntakePayload> | ChannelIntakePayload;
  onCardAction?(raw: Record<string, unknown>, host: PluginHostContext): Promise<ChannelCardActionPayload> | ChannelCardActionPayload;
  renderCard(card: OutboundCardPayload, host: PluginHostContext): Promise<Record<string, unknown>> | Record<string, unknown>;
  updateCard?(card: OutboundCardPayload, host: PluginHostContext): Promise<Record<string, unknown>> | Record<string, unknown>;
}

export interface KbSyncDoc {
  path: string;
  title?: string | null;
  category?: "rule" | "sop" | "decision" | "architecture" | "pitfall" | "contract" | "guide";
  tags?: string[];
  covers?: string[];
  markdown: string;
  source_url?: string | null;
  updated_at?: number | null;
}

export interface KbSourceProvider {
  sync(params: { project_id?: string | null; config: Record<string, unknown> }, host: PluginHostContext): Promise<KbSyncDoc[] | { docs: KbSyncDoc[] }> | KbSyncDoc[] | { docs: KbSyncDoc[] };
}

export interface HookInvokeParams {
  event: "before_turn_start" | "on_approval_request" | "before_commit" | "before_merge" | "before_outbound_share" | string;
  payload: Record<string, unknown>;
  config: Record<string, unknown>;
}

export interface HookDecision {
  /** before_turn_start：补充文本（受单轮 1,200 Token 共享上限约束） */
  additional_context?: string;
  /** on_approval_request：仅允许 "pass" | "deny" | "force_human"（"allow" 会被宿主强制钳制为 "pass"） */
  action?: "pass" | "deny" | "force_human";
  reason?: string;
  /** before_commit / before_merge 门禁结果 */
  status?: "pass" | "warn" | "block";
  message?: string;
  /** before_outbound_share：脱敏后的文本或额外替换词表 */
  redacted_text?: string;
  extra_patterns?: string[];
}

export interface TaskHook {
  invoke(params: HookInvokeParams, host: PluginHostContext): Promise<HookDecision> | HookDecision;
}

export type CommandHandler = (
  params: { command_id: string; project_id?: string | null; config: Record<string, unknown> },
  host: PluginHostContext,
) => Promise<Record<string, unknown>> | Record<string, unknown>;

export interface PluginHostContext {
  readonly config: Record<string, unknown>;
  readonly dataDir: string;
  readonly slug: string;
  getSecret(key: string): string | undefined;
  notify(method: string, params?: Record<string, unknown>): void;
  request<T = unknown>(method: string, params?: Record<string, unknown>): Promise<T>;
  emitChannelIntake(payload: ChannelIntakePayload): Promise<Record<string, unknown>>;
}

export interface PluginHandlers {
  slug?: string;
  capabilities?: string[];
  onInitialize?(params: InitializeParams, host: PluginHostContext): Promise<void> | void;
  channel?: ChannelProvider;
  kb?: KbSourceProvider;
  hook?: TaskHook;
  commands?: Record<string, CommandHandler> | CommandHandler;
  customMethods?: Record<string, (params: Record<string, unknown>, host: PluginHostContext) => Promise<unknown> | unknown>;
}

export declare function runStdioPlugin(handlers: PluginHandlers): PluginHostContext;
export declare function runOneshotHook(fn: (payload: Record<string, unknown>) => Promise<HookDecision> | HookDecision): Promise<never>;
