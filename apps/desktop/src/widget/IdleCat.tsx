/** 趴睡与醒来共用一套轮廓。透明底座保持命中范围稳定，避免抬头后移出指针。 */
export function IdleCat({ awake }: { awake: boolean }) {
  return (
    <g className="nap" data-testid="widget-idle-cat" data-awake={awake}
      transform="translate(290 276) scale(6)" strokeLinecap="round" strokeLinejoin="round">
      <rect x="7" y="10" width="126" height="82" rx="15" fill="transparent" />
      <g pointerEvents="none">
        <path className="nap-fur" d="M28 76C25 46 58 19 92 24C120 27 135 47 131 68Q127 89 98 90H46Q31 89 28 76Z" />
        <g className="nap-head">
          <path className="nap-fur" d="M9 57Q7 46 12 24Q13 18 19 21L36 31Q46 29 56 31L71 20Q76 17 78 23Q84 42 81 57C80 74 66 82 45 82C23 82 10 74 9 57Z" />
          <path className="nap-rose" d="M16 39L17 27L28 34ZM63 34L73 26L75 39Z" />
          <g className="nap-ink">
            {awake ? (
              <g fill="currentColor">
                <ellipse cx="29" cy="53" rx="4" ry="6" />
                <ellipse cx="60" cy="53" rx="4" ry="6" />
              </g>
            ) : (
              <path d="M22 54Q28 60 35 54M54 54Q60 60 67 54" stroke="currentColor" strokeWidth="3.3" fill="none" />
            )}
            <path d="M37 64Q41 68 45 63Q49 68 53 64" fill="none" stroke="currentColor" strokeWidth="2.2" />
          </g>
          <path className="nap-rose" d="M41 60Q45 58 49 60Q45 67 41 60" />
        </g>
        <path className="nap-paws" d="M20 86C18 74 41 72 42 85Q42 90 32 90Q21 90 20 86ZM47 86C46 74 68 73 69 85Q69 90 58 90Q48 90 47 86Z" />
        <g className="nap-tail" fill="none">
          <path d="M77 82C109 89 135 73 122 52C113 38 91 44 94 60Q95 68 104 66" className="nap-tail-edge" strokeWidth="20" />
          <path d="M77 82C109 89 135 73 122 52C113 38 91 44 94 60Q95 68 104 66" stroke="currentColor" strokeWidth="14" />
        </g>
        {awake ? (
          <path d="M81 3L85 -5M90 11L100 7" fill="none" stroke="var(--accent)" strokeWidth="3.5" />
        ) : (
          <path d="M78 9H87L78 18H87M96 -7H109L96 6H109" fill="none" stroke="var(--accent)" strokeWidth="3.3" />
        )}
      </g>
    </g>
  );
}
