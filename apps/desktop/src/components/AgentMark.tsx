import { Icon } from "./Icon";
import { marks, agentAsset } from "./agentAssets";
import { botBrandEngine } from "../roomMentions";

export function AgentMark({ engine, name }: { engine?: string; name?: string }) {
  if (!engine) return null;
  const isBot = engine.startsWith("bot:");
  const resolved = marks.has(engine)
    ? engine
    : isBot
      ? (botBrandEngine(name ?? "") ?? botBrandEngine(engine.slice(4)) ?? undefined)
      : undefined;
  const mark = resolved ? marks.get(resolved) : undefined;
  const src = resolved ? agentAsset(resolved) : undefined;
  const image = `url("${src}")`;
  return (
    <span className="agent-mark" data-engine={resolved ?? engine} aria-hidden="true">
      {!src ? <Icon name={isBot ? "bot" : "terminal"} /> :
        mark?.endsWith("-color") ? <img src={src} alt="" /> :
        <span style={{ maskImage: image, WebkitMaskImage: image }} />}
    </span>
  );
}
