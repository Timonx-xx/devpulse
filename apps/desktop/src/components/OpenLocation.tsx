import { useEffect, useRef, useState } from "react";
import { api, type TaskPlaces } from "../api";
import { detectIsMac } from "../shortcuts";
import { toastError } from "../store";
import { Icon } from "./Icon";
import { Menu, MenuItem } from "./Menu";

const NONE: TaskPlaces = { project: null, worktree: null, session: null };

/** 本机可打开的目录。首次派活才建隔离工作区、归档会释放它，所以随 `stamp` 变化重新查询。 */
export function useTaskPlaces(taskId: string, foreign: boolean, stamp: string): TaskPlaces {
  const [places, setPlaces] = useState(NONE);
  useEffect(() => {
    let live = true;
    if (foreign) { setPlaces(NONE); return; }
    Promise.resolve(api.taskPlaces?.(taskId)).then((p) => live && setPlaces(p ?? NONE), () => live && setPlaces(NONE));
    return () => { live = false; };
  }, [taskId, foreign, stamp]);
  return places;
}

const fileManager = () => (detectIsMac() ? "访达" : "文件管理器");
const terminalLabel = (p: TaskPlaces) => (p.project ? "在项目根目录打开终端" : "在会话目录打开终端");
const hasPlace = (p: TaskPlaces) => !!(p.project || p.worktree || p.session);

const openFolder = (taskId: string, place: "project" | "worktree") => api.taskOpenFolder(taskId, place).catch((e) => toastError(e, "打开目录失败"));
const openTerminal = (taskId: string) => api.taskOpenTerminal(taskId).catch((e) => toastError(e, "打开终端失败"));

/** 窄窗格顶栏放不下时，放进「更多」菜单的同一组动作。 */
export function OpenLocationItems({ taskId, places, onDone }: { taskId: string; places: TaskPlaces; onDone: () => void }) {
  const fm = fileManager();
  return (
    <>
      {places.project && <MenuItem icon="folder" onClick={() => { onDone(); openFolder(taskId, "project"); }}>在{fm}打开项目目录</MenuItem>}
      {places.worktree && <MenuItem icon="branch" onClick={() => { onDone(); openFolder(taskId, "worktree"); }}>在{fm}打开独立工作区</MenuItem>}
    </>
  );
}

export function OpenTerminalItem({ taskId, places, onDone }: { taskId: string; places: TaskPlaces; onDone: () => void }) {
  if (!hasPlace(places)) return null;
  return <MenuItem icon="terminal" onClick={() => { onDone(); openTerminal(taskId); }}>{terminalLabel(places)}</MenuItem>;
}

/** 任务页顶栏的「打开目录」与「打开终端」。两个目录都在时弹菜单选择，只有一个时直接打开。 */
export function OpenLocationButtons({ taskId, places }: { taskId: string; places: TaskPlaces }) {
  const fm = fileManager();
  const [open, setOpen] = useState(false);
  const btn = useRef<HTMLButtonElement>(null);
  const { project, worktree } = places;
  if (!hasPlace(places)) return null;
  const both = !!project && !!worktree;
  const only = project ? "打开项目目录" : "打开独立工作区";
  return (
    <>
      {(project || worktree) && (
        <button ref={btn} className="btn icon ghost tb-fold" aria-haspopup={both ? "menu" : undefined} aria-expanded={both ? open : undefined}
          title={both ? `在${fm}打开项目目录或独立工作区` : `在${fm}${only}`} aria-label={both ? "打开目录" : only}
          onClick={() => (both ? setOpen(true) : openFolder(taskId, project ? "project" : "worktree"))}>
          <Icon name="folder" />
        </button>
      )}
      <button className="btn icon ghost tb-fold" title={terminalLabel(places)} aria-label={terminalLabel(places)} onClick={() => openTerminal(taskId)}>
        <Icon name="terminal" />
      </button>
      {open && (
        <Menu anchor={{ el: btn.current!, align: "right" }} onClose={() => setOpen(false)}>
          <OpenLocationItems taskId={taskId} places={places} onDone={() => setOpen(false)} />
        </Menu>
      )}
    </>
  );
}
