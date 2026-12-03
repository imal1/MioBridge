import { SourceTextEditor } from '@/components/shared/SourceTextEditor'
import { OperationNotice } from '@/components/shared/OperationNotice'
import { EditorActions, OperationDialog } from '@/components/shared/OperationDialog'
import { OperationAction } from '@/components/shared/OperationAction'
import { apiService } from "@/lib/api";
import { Terminal, TerminalContent, TerminalHeader, TerminalTitle, TerminalCopyButton, TerminalClearButton } from '@/components/ai-elements/terminal';
import { ArrowLeftRight, LoaderCircle } from 'lucide-react';
import { useCallback, useState } from "react";

interface ConvertModalProps {
  isOpen: boolean;
  onClose: () => void;
}

const ConvertModal = ({ isOpen, onClose }: ConvertModalProps) => {
  const [inputText, setInputText] = useState("");
  const [outputYaml, setOutputYaml] = useState("");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleConvert = useCallback(async () => {
    if (!inputText.trim()) {
      setError("请输入原始订阅文本");
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const result = await apiService.convertContent(inputText);
      if (result.success && result.data?.clashConfig) {
        setOutputYaml(result.data.clashConfig);
      } else {
        setError(result.error || "转换失败");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "转换失败");
    } finally {
      setLoading(false);
    }
  }, [inputText]);

  const handleClearInput = useCallback(() => {
    setInputText("");
    setError(null);
  }, []);

  const handleClearOutput = useCallback(() => setOutputYaml(""), []);

  const handleClose = useCallback(() => {
    setInputText("");
    setOutputYaml("");
    setError(null);
    onClose();
  }, [onClose]);

  return (
    <OperationDialog open={isOpen} onOpenChange={handleClose} className="max-w-6xl"
        heading="订阅内容转换" description="输入节点链接，转换为 Clash YAML 配置">

        <div className="grid min-w-0 gap-5 lg:grid-cols-2">
          <SourceTextEditor value={inputText} onChange={setInputText} onClear={handleClearInput} />
          {/* Output */}
          <div className="flex flex-col min-h-0">
            <Terminal output={outputYaml} onClear={handleClearOutput} autoScroll={false}>
              <TerminalHeader>
                <TerminalTitle>Clash YAML 配置</TerminalTitle>
                <div className="flex gap-1">
                  <TerminalCopyButton aria-label="复制 Clash YAML" disabled={!outputYaml} onError={() => setError('复制失败')} />
                  <TerminalClearButton disabled={!outputYaml} />
                </div>
              </TerminalHeader>
              <TerminalContent className="min-h-32 lg:min-h-72" />
            </Terminal>
            <p className="text-[11px] text-[var(--muted-foreground)] mt-1.5">
              生成的 YAML 配置可直接用于 Clash 客户端
            </p>
          </div>
        </div>

        {/* Error */}
        {error && (
          <OperationNotice variant="destructive">{error}</OperationNotice>
        )}

        <EditorActions onCancel={handleClose} cancelLabel="关闭" className="mt-4">
          <OperationAction
            onClick={handleConvert}
            pending={loading} disabled={!inputText.trim()}
            className="gap-2 rounded-lg text-sm h-9"
          >
            {loading ? (
              <LoaderCircle className="w-4 h-4 animate-spin" />
            ) : (
              <ArrowLeftRight className="w-4 h-4" />
            )}
            {loading ? "转换中..." : "转换"}
          </OperationAction>
        </EditorActions>
      </OperationDialog>
  );
};

export default ConvertModal;
