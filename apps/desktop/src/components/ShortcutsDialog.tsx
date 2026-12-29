import { detectIsMac, formatShortcutKeys, shortcutGroups } from "../shortcuts";
import { Dialog } from "./Dialog";

export function ShortcutsDialog({
  os,
  onClose,
}: {
  os?: string | null;
  onClose: () => void;
}) {
  const isMac = detectIsMac(os);
  const platformLabel = isMac ? "macOS" : "Windows / Linux";

  return (
    <Dialog
      wide
      title="快捷键清单"
      onClose={onClose}
      actions={
        <button type="button" className="btn primary" onClick={onClose}>
          知道了
        </button>
      }
    >
      <div className="shortcuts-head">
        <span className="muted small">
          当前键位展示已适配 <b>{platformLabel}</b>（随时按 <kbd className="kbd">{isMac ? "⌘" : "Ctrl"}</kbd> + <kbd className="kbd">/</kbd> 呼出）
        </span>
      </div>
      <div className="shortcuts-groups">
        {shortcutGroups(isMac).map((group) => (
          <section key={group.id} className="shortcuts-group">
            <h4>{group.title}</h4>
            <div className="shortcuts-list">
              {group.items.map((item) => {
                const rendered = formatShortcutKeys(item.keys, isMac);
                return (
                  <div key={item.id} className="shortcut-row">
                    <div className="shortcut-meta">
                      <span className="shortcut-label">{item.label}</span>
                      <span className="muted small">{item.desc}</span>
                    </div>
                    <div className="shortcut-keys" aria-label={rendered.join(" + ")}>
                      {rendered.map((k, idx) => (
                        <span key={`${item.id}-${idx}`} className="shortcut-key-wrap">
                          {idx > 0 && <span className="shortcut-plus">+</span>}
                          <kbd className="kbd">{k}</kbd>
                        </span>
                      ))}
                    </div>
                  </div>
                );
              })}
            </div>
          </section>
        ))}
      </div>
    </Dialog>
  );
}
