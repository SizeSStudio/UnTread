// 看文件 (08 §触6.4): /file?via=file|image|blob&kind=…&name=…&path=…|sha=…&lane=…&personal=1 — see src/files/Viewer.tsx.
import { useLocalSearchParams } from 'expo-router'
import { FileViewer } from '../src/files/Viewer.tsx'

export default function FilePage() {
  const params = useLocalSearchParams<Record<string, string>>()
  return <FileViewer params={params} />
}
