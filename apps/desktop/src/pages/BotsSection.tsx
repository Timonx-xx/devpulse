import { canManageBots } from "../botAdmin";
import { Group, Row } from "../components/Form";
import { PrivateBots } from "../components/PrivateBots";
import { useStore } from "../store";

/** 设置 → Bot：仅团队管理员可用；未加入团队时由本机用户自己管理。 */
export function BotsSection() {
  if (useStore(canManageBots)) return <PrivateBots />;
  return (
    <Group>
      <Row label="仅团队管理员可管理 Bot" desc="需要接入 Bot 时，请联系团队管理员" />
    </Group>
  );
}
