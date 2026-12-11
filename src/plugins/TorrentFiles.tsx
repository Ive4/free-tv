import { Button } from "../components/ui";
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
        <Button size="sm" disabled={busy} onClick={() => onChoose(file.index)}>
          {file.name} · {(file.length / (1024 * 1024)).toFixed(1)} MiB
        </Button>
      </li>)}
    </ul>
    <Button size="sm" onClick={onCancel}>取消选文件</Button>
  </section>;
}
