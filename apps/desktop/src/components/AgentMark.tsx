import { Icon } from "./Icon";
import { marks, agentAsset } from "./agentAssets";

export function AgentMark({ engine }: { engine?: string }) {
  if (!engine) return null;
  const mark = marks.get(engine);
  const src = agentAsset(engine);
  const image = `url("${src}")`;
  return (
    <span className="agent-mark" data-engine={engine} aria-hidden="true">
      {!src ? <Icon name="terminal" /> :
        mark?.endsWith("-color") ? <img src={src} alt="" /> :
        <span style={{ maskImage: image, WebkitMaskImage: image }} />}
    </span>
  );
}
