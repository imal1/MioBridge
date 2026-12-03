import { OperationAction } from './shared/OperationAction';
import { useTheme } from "./ThemeProvider";
import { Moon, Sun } from "lucide-react";

export default function ThemeToggle() {
  const { theme, toggleTheme } = useTheme();

  return (
    <OperationAction size="icon" variant="ghost"
      onClick={toggleTheme}
      className="relative inline-flex h-9 w-9 items-center justify-center rounded-2xl bg-[var(--surface-container)] text-[var(--muted-foreground)] transition-[transform,background-color,color] duration-700 ease-[var(--motion)] hover:-translate-y-0.5 hover:bg-[var(--surface-container-high)] hover:text-[var(--foreground)]"
      aria-label={theme === "light" ? "切换到夜间模式" : "切换到日间模式"}
      title={theme === "light" ? "夜间模式" : "日间模式"}
    >
      <span
        className={`absolute transition-[transform,opacity] duration-700 ease-[var(--motion)] ${
          theme === "light"
            ? "opacity-100 rotate-0 scale-100"
            : "opacity-0 -rotate-90 scale-50"
        }`}
      >
        <Moon className="w-4 h-4" />
      </span>
      <span
        className={`absolute transition-[transform,opacity] duration-700 ease-[var(--motion)] ${
          theme === "dark"
            ? "opacity-100 rotate-0 scale-100"
            : "opacity-0 rotate-90 scale-50"
        }`}
      >
        <Sun className="w-4 h-4" />
      </span>
    </OperationAction>
  );
}
