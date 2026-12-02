import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";
import { apiService } from "@/lib/api";
import { Terminal, TerminalContent, TerminalHeader, TerminalTitle, TerminalCopyButton, TerminalClearButton } from '@/components/ai-elements/terminal';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Label } from '@/components/ui/label';
import { ArrowLeftRight, Eraser, LoaderCircle } from 'lucide-react';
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
    <Dialog open={isOpen} onOpenChange={handleClose}>
      <DialogContent className="max-w-6xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2.5 text-lg" style={{ fontFamily: "var(--font-display)" }}>
            订阅内容转换
          </DialogTitle>
          <DialogDescription>
            输入原始订阅文本（raw.txt 格式），转换为 Clash YAML 配置
          </DialogDescription>
        </DialogHeader>

        <div className="grid min-w-0 gap-5 lg:grid-cols-2">
          {/* Input */}
          <div className="flex flex-col min-h-0">
            <div className="flex items-center justify-between mb-2.5">
              <Label htmlFor="convert-source">原始订阅文本</Label>
              <Button
                variant="outline"
                size="sm"
                onClick={handleClearInput}
                disabled={!inputText}
                className="gap-1.5 rounded-lg text-xs h-8"
              >
                <Eraser className="w-3.5 h-3.5" />
                清空
              </Button>
            </div>
            <Textarea
              id="convert-source"
              className="flex-1 min-h-40 lg:min-h-80 font-mono text-sm resize-none rounded-xl"
              value={inputText}
              onChange={(e) => setInputText(e.target.value)}
              placeholder="粘贴包含节点链接的原始文本，支持 vmess://, ss://, trojan:// 等协议..."
            />
            <p className="text-[11px] text-[var(--muted-foreground)] mt-1.5">
              支持 vmess:// · ss:// · trojan:// · vless:// · hysteria2:// · tuic://
            </p>
          </div>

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
          <Alert variant="destructive"><AlertDescription>{error}</AlertDescription></Alert>
        )}

        <DialogFooter className="mt-4">
          <Button variant="outline" onClick={handleClose} className="rounded-lg text-sm h-9">
            关闭
          </Button>
          <Button
            onClick={handleConvert}
            disabled={loading || !inputText.trim()}
            className="gap-2 rounded-lg text-sm h-9"
          >
            {loading ? (
              <LoaderCircle className="w-4 h-4 animate-spin" />
            ) : (
              <ArrowLeftRight className="w-4 h-4" />
            )}
            {loading ? "转换中..." : "转换"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
};

export default ConvertModal;
