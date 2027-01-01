import type { WidgetTaskStatus } from "./widgetModel";

type Mood = "sleep" | "awake" | WidgetTaskStatus;

/** 脸、胸口和前爪共用同一套轮廓，抛接尾巴由舞台按球的位置绘制。 */
export function WidgetCat({ mood }: { mood: Mood }) {
  const idle = mood === "sleep" || mood === "awake";
  const worried = mood === "failed";
  const eyesClosed = mood === "sleep" || mood === "unread";
  return (
    <g className="kitten" data-testid={idle ? "widget-idle-cat" : "widget-task-cat"}
      data-mood={mood} data-awake={mood === "awake"}
      transform={idle ? "translate(290 276) scale(6)" : "translate(146 300) scale(5.7)"}
      strokeLinecap="round" strokeLinejoin="round">
      <rect x="7" y="11" width="126" height="80" rx="20" fill="transparent" />
      <g pointerEvents="none">
        <path className="kitten-coat" d="M30 77C20 57 54 31 89 32C134 32 146 89 103 90H52Q33 90 30 77Z" />
        <path className="kitten-bib" d="M33 66Q68 47 86 81Q80 91 36 88Z" />
        <g data-lean="">
          <g className="kitten-head">
            <path className="kitten-coat" d="M9 47C8 36 10 15 16 14Q21 12 36 25Q47 22 58 25C71 13 77 11 80 17Q84 26 83 45C94 69 75 81 47 81C17 81 0 69 9 47Z" />
            <path className="kitten-pink" d="M15 39Q14 30 17 21Q21 22 29 30Q22 32 15 39ZM64 30Q72 22 76 21Q79 28 78 39Q72 32 64 30Z" />
            <path className="kitten-bib" d="M11 60C25 63 32 62 40 50Q46 40 52 50C60 62 68 63 82 60C80 72 65 79 46 79C28 79 13 72 11 60Z" />
            {eyesClosed || worried ? (
              <path className="kitten-lids" fill="none" strokeWidth="3.2"
                d={worried ? "M20 47L30 51L20 54M72 47L62 51L72 54" :
                  mood === "sleep" ? "M19 50Q25 57 32 50M60 50Q67 57 73 50" : "M19 53Q25 44 32 53M60 53Q67 44 73 53"} />
            ) : (
              <g>
                {[25, 65].map(x => (
                  <g key={x} transform={`translate(${x} 50)`}>
                    <ellipse className="kitten-iris" rx="7" ry="8" />
                    <g data-gaze="">
                      <ellipse className="kitten-ink" rx="5" ry="6" />
                      <circle className="kitten-bib" cx="-1.6" cy="-3" r="2" />
                    </g>
                  </g>
                ))}
              </g>
            )}
            <path className="kitten-mouth" d={worried ? "M42 68Q46 63 50 68" : "M38 64Q42 68 46 63Q50 68 54 64"} fill="none" strokeWidth="2.1" />
            <path className="kitten-nose" d="M42 60Q41 57 46 57T50 60L47 63Q46 64 45 63Z" />
            <path className="kitten-whiskers" d="M19 62L3 59M19 66L5 69M73 62L89 59M73 66L87 69" fill="none" strokeWidth="1.6" />
          </g>
        </g>
        <path className="kitten-paws" d="M18 86C17 75 38 73 39 85Q39 91 29 91Q18 91 18 86ZM48 86C47 75 67 73 68 85Q68 91 58 91Q48 91 48 86Z" />
        {idle && (
          <g className="kitten-tail" fill="none">
            <path d="M79 83C112 89 135 68 119 52C108 41 95 51 101 61" className="kitten-edge" strokeWidth="21" />
            <path d="M79 83C112 89 135 68 119 52C108 41 95 51 101 61" className="kitten-dark" strokeWidth="16" />
          </g>
        )}
        {mood === "sleep" && <path d="M88 18H96L88 26H96M103 3H115L103 15H115" fill="none" stroke="var(--accent)" strokeWidth="3" />}
        {(mood === "attention" || mood === "awake") &&
          <path d="M87 8L92 -1M96 16L107 11" fill="none" stroke="var(--accent)" strokeWidth="3.5" />}
      </g>
    </g>
  );
}
