export function ClaimButtons({ claiming, deleting, onClaim }: {
  claiming: boolean;
  deleting: boolean;
  onClaim: (startAgent: boolean) => void;
}) {
  return (
    <>
      <button
        type="button"
        className="btn small"
        disabled={claiming || deleting}
        onClick={() => onClaim(false)}
      >
        {claiming ? "认领中…" : "认领"}
      </button>
      <button
        type="button"
        className="btn primary small"
        disabled={claiming || deleting}
        onClick={() => onClaim(true)}
      >
        认领并让 Agent 开工
      </button>
    </>
  );
}
