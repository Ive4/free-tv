import { type TorrentFileChoice } from "./client";

export default function TorrentFiles({ files, busy, onChoose, onCancel }: {
  files: TorrentFileChoice[];
  busy: boolean;
  onChoose: (index: number) => void;
  onCancel: () => void;
}) {
  return <section className="hpp-playback-options" aria-label="选择种子文件">
    <h2>选择种子文件</h2>
    <ul className="max-h-64 overflow-auto">
      {files.map(file => <li key={file.index}>
        <button type="button" disabled={busy} onClick={() => onChoose(file.index)}>
          {file.name} · {(file.length / (1024 * 1024)).toFixed(1)} MiB
        </button>
      </li>)}
    </ul>
    <button type="button" onClick={onCancel}>取消选文件</button>
  </section>;
}
