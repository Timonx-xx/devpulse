import type { WidgetTaskStatus } from "./widgetModel";

type Mood = "sleep" | "awake" | WidgetTaskStatus;

/** 1536 × 1024 原稿线条小猫与毛线球路径，桌面小组件与新任务首页共用同一角色造型。 */
export const KITTEN_PATHS = {
  tail: "M284 664C237 616 230 562 266 509C296 462 349 429 348 371C348 344 336 328 319 317C287 297 237 305 217 341",
  coatFill: "M284 664L493 467L690 524L785 605L792 677L643 707L527 698L427 704Z",
  body: "M284 664C283 567 389 451 503 452C590 452 646 511 690 524M431 642C504 629 536 670 527 698C527 710 513 718 490 719Q454 721 381 720C320 720 284 702 284 664",
  head: "M690 524C713 481 753 438 790 423Q798 419 801 431Q810 451 816 488C837 473 874 450 891 447Q898 445 896 459Q894 484 885 522Q910 560 892 606Q889 613 896 620C920 644 850 706 759 644",
  paws: "M759 644C822 691 918 654 944 686C971 724 914 733 853 720C719 686 636 741 527 698",
  idleThread: "M949 708C1010 738 1045 684 1098 688C1146 692 1144 721 1245 721",
  ballWeave: "M1189 695Q1197 609 1273 579M1213 713Q1220 632 1297 596M1174 626Q1211 625 1237 640M1231 652Q1269 666 1289 704M1192 596Q1208 600 1224 610M1251 628Q1286 646 1307 682",
} as const;

/** 直接使用 1536 × 1024 原稿坐标。爪尖 (949,708) 映射到任务舞台 (855,798)。 */
export function WidgetCat({ mood }: { mood: Mood }) {
  const idle = mood === "sleep" || mood === "awake";
  return (
    <g className="kitten" data-testid={idle ? "widget-idle-cat" : "widget-task-cat"}
      data-mood={mood} data-awake={mood === "awake"}
      transform={idle ? "translate(210 400) scale(4.5)" : "translate(180 438) scale(4.5)"}
      strokeLinecap="round" strokeLinejoin="round">
      <rect x="5" y="25" width={idle ? 222 : 144} height="62" rx="23" fill="transparent" stroke="none" />
      <g pointerEvents="none" transform="translate(150 80) scale(0.204081633) translate(-949 -708)">
        <path className="kitten-tail" d={KITTEN_PATHS.tail} fill="none" />
        <path className="kitten-coat" stroke="none" d={KITTEN_PATHS.coatFill} />
        <path className="kitten-coat" d={KITTEN_PATHS.body} />
        <g data-lean="">
          <g className="kitten-head">
            <path className="kitten-coat" d={KITTEN_PATHS.head} />
            {mood === "failed" || mood === "unread" ?
              <path fill="none" d={mood === "failed" ? "M838 584L866 599L838 610" : "M834 603Q854 574 874 603"} /> :
              <circle data-gaze="" cx="854" cy="599" r="10.5" fill="currentColor" stroke="none" />}
          </g>
        </g>
        <g data-paw="">
          <path className="kitten-paws kitten-coat" d={KITTEN_PATHS.paws} />
        </g>
        {idle && (
          <g className="kitten-toy" fill="none">
            <path d={KITTEN_PATHS.idleThread} />
            <circle cx="1245" cy="647" r="74" />
            <path d={KITTEN_PATHS.ballWeave} />
          </g>
        )}
        {mood === "attention" && <path className="kitten-toy" d="M900 404L925 365M930 434L980 414" />}
      </g>
    </g>
  );
}
