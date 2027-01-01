import type { WidgetTaskStatus } from "./widgetModel";

type Mood = "sleep" | "awake" | WidgetTaskStatus;

/** 以设计稿尾尖为横轴原点。前爪端点 (150,80) 在任务舞台映射到 (855,798)。 */
export function WidgetCat({ mood }: { mood: Mood }) {
  const idle = mood === "sleep" || mood === "awake";
  return (
    <g className="kitten" data-testid={idle ? "widget-idle-cat" : "widget-task-cat"}
      data-mood={mood} data-awake={mood === "awake"}
      transform={idle ? "translate(210 400) scale(4.5)" : "translate(180 438) scale(4.5)"}
      strokeLinecap="round" strokeLinejoin="round">
      <rect x="5" y="25" width={idle ? 222 : 144} height="62" rx="23" fill="transparent" stroke="none" />
      <g pointerEvents="none">
        <path className="kitten-tail" d="M14 73C-15 43 42 30 23 6C17 -2 5 -1 0 7" fill="none" />
        <path className="kitten-coat" stroke="none" d="M14 73L73 35L97 44L121 63L109 79L62 80Z" />
        <path className="kitten-coat" d="M14 73C13 50 42 25 69 31C83 34 90 41 97 44M62 80Q61 85 48 85H28Q14 85 14 73" />
        <g data-lean="">
          <g className="kitten-head">
            <path className="kitten-coat" d="M97 44Q105 29 118 23Q121 22 123 37Q137 27 139 29L137 44Q142 52 138 62Q144 68 134 73Q125 78 110 69" />
            {mood === "running" || mood === "awake" || mood === "attention" ?
              <circle data-gaze="" cx="130" cy="59" r="2.45" fill="currentColor" stroke="none" /> :
              <path fill="none" d={mood === "failed" ? "M127 56L133 59L127 61" :
                mood === "unread" ? "M126 60Q130 54 134 60" : "M126 59Q130 63 134 59"} />}
          </g>
        </g>
        <g data-paw="">
          <path className="kitten-paws kitten-coat" d="M110 69Q117 75 133 75Q151 74 150 81Q150 87 135 85Q105 81 88 84Q72 84 62 80" />
        </g>
        <path className="kitten-coat" d="M44 69C60 66 70 80 57 84Q54 85 47 85" />
        {idle && (
          <g className="kitten-toy" fill="none">
            <path d="M151 82C170 88 169 72 188 80Q197 85 209 85" />
            <circle cx="209" cy="70" r="15" />
            <path d="M195 76Q199 61 212 56M202 83Q206 66 220 61M196 64Q213 67 219 81M201 58Q217 61 223 74" />
          </g>
        )}
        {mood === "attention" && <path className="kitten-toy" d="M140 18L145 10M146 24L156 20" />}
      </g>
    </g>
  );
}
