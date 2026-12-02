import { useState } from 'react';
import type { KernelDetection } from '@/lib/types';
import { KERNEL_TYPES, type KernelType, type NodeKernelConfig } from '@/lib/types';
import { badgeVariants } from '@/components/ui/badge';
import { Checkbox } from '@/components/ui/checkbox';
import { Label } from '@/components/ui/label';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';

const KERNEL_LABELS: Record<KernelType, string> = {
  'sing-box': 'Sing-Box',
  xray: 'Xray',
  v2ray: 'V2Ray',
};

interface KernelDetectionDialogProps {
  open: boolean;
  detections: KernelDetection[];
  /** 当前已监控的内核及其配置路径；保存时必须原样保留用户已有的自定义路径。 */
  monitored: NodeKernelConfig[];
  submitting?: boolean;
  selectionLocked?: boolean;
  error?: string | null;
  confirmLabel?: string;
  onCancel: () => void;
  onConfirm: (kernels: NodeKernelConfig[]) => void;
}

export function KernelDetectionDialog({
  open,
  detections,
  monitored,
  submitting = false,
  selectionLocked = false,
  error = null,
  confirmLabel = '确认并部署',
  onCancel,
  onConfirm,
}: KernelDetectionDialogProps) {
  const [selected, setSelected] = useState<Set<KernelType>>(() => new Set(monitored.map(item => item.type)));
  const detectionsByType = new Map(detections.map(detection => [detection.type, detection]));
  const configuredPaths = new Map(monitored.map(item => [item.type, item.configPath]));

  const setChecked = (type: KernelType, checked: boolean) => {
    setSelected(previous => {
      const next = new Set(previous);
      if (checked) next.add(type);
      else next.delete(type);
      return next;
    });
  };

  const confirm = () => {
    const kernels = KERNEL_TYPES.flatMap(type => {
      if (!selected.has(type)) return [];
      // 已监控内核沿用用户既有的配置路径；只有新加入的内核才回落到检测到的默认路径。
      const configPath = configuredPaths.get(type) ?? detectionsByType.get(type)?.defaultConfigPath;
      return [{ type, ...(configPath ? { configPath } : {}) }];
    });
    onConfirm(kernels);
  };

  return (
    <Dialog open={open} onOpenChange={nextOpen => { if (!nextOpen && !submitting) onCancel(); }}>
      <DialogContent className="max-h-[90dvh] max-w-2xl overflow-y-auto">
        <DialogHeader>
          <DialogTitle>选择监听内核</DialogTitle>
          <DialogDescription>选择至少一个内核。缺失的内核会在部署时安装。</DialogDescription>
        </DialogHeader>
        {error ? <Alert variant="destructive"><AlertDescription>{error}</AlertDescription></Alert> : null}
        <div className="grid gap-3">
          {KERNEL_TYPES.map(type => {
            const detection = detectionsByType.get(type);
            const installed = detection?.installed ?? false;
            return (
              <Label key={type} htmlFor={`kernel-${type}`} className="flex cursor-pointer items-start gap-4 rounded-2xl border bg-card p-4 leading-normal">
                <Checkbox
                  id={`kernel-${type}`}
                  className="mt-1"
                  checked={selected.has(type)}
                  disabled={selectionLocked || submitting}
                  onCheckedChange={checked => setChecked(type, checked === true)}
                  aria-label={`${KERNEL_LABELS[type]} ${installed ? '加入监听' : '安装并监听'}`}
                />
                <span className="min-w-0 flex-1">
                  <span className="flex flex-wrap items-center justify-between gap-2">
                    <span className="font-semibold">{KERNEL_LABELS[type]}</span>
                    <span className={badgeVariants({ variant: installed ? 'secondary' : 'outline' })}>{installed ? '已安装' : '未安装'}</span>
                  </span>
                  <span className="mt-2 block text-sm text-muted-foreground">
                    {detection?.version || detection?.error || '未检测到版本'}
                  </span>
                  <span className="mt-1 block break-all text-xs text-muted-foreground">
                    {configuredPaths.get(type)
                      ? `当前配置：${configuredPaths.get(type)}`
                      : `默认配置：${detection?.defaultConfigPath || '未知'}`}
                  </span>
                  <span className="mt-2 block text-sm font-medium text-primary">
                    {installed ? '加入监听' : '安装并监听'}
                  </span>
                </span>
              </Label>
            );
          })}
        </div>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={submitting} onClick={onCancel}>取消</Button>
          <Button type="button" disabled={selected.size === 0 || submitting} onClick={confirm}>{confirmLabel}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
