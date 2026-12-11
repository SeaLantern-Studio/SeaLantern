/**
 * 自动任务可选的图标和颜色。
 *
 * 图标是精选的一小组 lucide 图标，按用途分组；保存时只存名字，名字不认识时退回默认图标。
 * 颜色只改图标线条，底色始终表示触发方式（定时蓝、事件橙），所以只给预设色，不给色板。
 */
import type { Component } from "vue";
import {
  Activity,
  AlarmClock,
  Archive,
  Ban,
  Bell,
  Bug,
  CalendarClock,
  Castle,
  Clock,
  CloudUpload,
  Compass,
  Cpu,
  Crown,
  Database,
  Download,
  FileText,
  Flame,
  FolderArchive,
  Gem,
  Gift,
  Globe,
  Hand,
  HardDrive,
  HeartPulse,
  Hourglass,
  Lock,
  Mail,
  Map as MapIcon,
  Megaphone,
  MessageSquare,
  Moon,
  Mountain,
  Package,
  PartyPopper,
  Pickaxe,
  Play,
  Plug,
  Power,
  RefreshCw,
  RotateCw,
  Save,
  Server,
  Settings,
  Shield,
  ShieldAlert,
  Siren,
  Skull,
  Smile,
  Sparkles,
  Star,
  Sun,
  Sunrise,
  Swords,
  Terminal,
  Timer,
  Trash2,
  TreePine,
  TriangleAlert,
  Trophy,
  UserMinus,
  UserPlus,
  Users,
  Wrench,
  Zap,
} from "lucide-vue-next";
import type { AutomationTrigger } from "@api/automation";

export interface IconGroup {
  /** 分组标题的 i18n 键后缀：automation.icon_group_<key>。 */
  key: string;
  icons: [name: string, component: Component][];
}

export const ICON_GROUPS: IconGroup[] = [
  {
    key: "server",
    icons: [
      ["server", Server],
      ["power", Power],
      ["play", Play],
      ["rotate-cw", RotateCw],
      ["refresh-cw", RefreshCw],
      ["terminal", Terminal],
      ["cpu", Cpu],
      ["hard-drive", HardDrive],
      ["database", Database],
      ["plug", Plug],
      ["wrench", Wrench],
      ["settings", Settings],
      ["globe", Globe],
    ],
  },
  {
    key: "files",
    icons: [
      ["archive", Archive],
      ["save", Save],
      ["folder-archive", FolderArchive],
      ["cloud-upload", CloudUpload],
      ["download", Download],
      ["package", Package],
      ["file-text", FileText],
      ["trash", Trash2],
    ],
  },
  {
    key: "players",
    icons: [
      ["megaphone", Megaphone],
      ["message-square", MessageSquare],
      ["bell", Bell],
      ["mail", Mail],
      ["hand", Hand],
      ["smile", Smile],
      ["users", Users],
      ["user-plus", UserPlus],
      ["user-minus", UserMinus],
      ["crown", Crown],
      ["gift", Gift],
      ["party-popper", PartyPopper],
    ],
  },
  {
    key: "safety",
    icons: [
      ["shield", Shield],
      ["shield-alert", ShieldAlert],
      ["lock", Lock],
      ["ban", Ban],
      ["triangle-alert", TriangleAlert],
      ["siren", Siren],
      ["bug", Bug],
      ["activity", Activity],
      ["heart-pulse", HeartPulse],
    ],
  },
  {
    key: "time",
    icons: [
      ["calendar-clock", CalendarClock],
      ["clock", Clock],
      ["alarm-clock", AlarmClock],
      ["timer", Timer],
      ["hourglass", Hourglass],
      ["sunrise", Sunrise],
      ["sun", Sun],
      ["moon", Moon],
      ["zap", Zap],
    ],
  },
  {
    key: "game",
    icons: [
      ["swords", Swords],
      ["pickaxe", Pickaxe],
      ["tree-pine", TreePine],
      ["mountain", Mountain],
      ["map", MapIcon],
      ["compass", Compass],
      ["castle", Castle],
      ["gem", Gem],
      ["flame", Flame],
      ["skull", Skull],
      ["trophy", Trophy],
      ["star", Star],
      ["sparkles", Sparkles],
    ],
  },
];

const ICONS: Record<string, Component> = Object.fromEntries(
  ICON_GROUPS.flatMap((group) => group.icons),
);

/** 没选图标时按触发方式显示的默认图标。 */
export const DEFAULT_ICONS: Record<AutomationTrigger["kind"], string> = {
  schedule: "calendar-clock",
  event: "zap",
};

export function resolveIcon(name: string | null, kind: AutomationTrigger["kind"]): Component {
  return (name && ICONS[name]) || ICONS[DEFAULT_ICONS[kind]];
}

/** 预设的线条颜色，亮暗主题下在两种底色上都看得清。 */
export const ICON_COLORS: [name: string, value: string][] = [
  ["red", "#ef4444"],
  ["orange", "#f97316"],
  ["amber", "#f59e0b"],
  ["green", "#22c55e"],
  ["teal", "#14b8a6"],
  ["blue", "#3b82f6"],
  ["violet", "#8b5cf6"],
  ["pink", "#ec4899"],
  ["gray", "#64748b"],
];

const COLORS: Record<string, string> = Object.fromEntries(ICON_COLORS);

/** 线条颜色；为空或不认识时返回 undefined，沿用触发方式的颜色。 */
export function resolveColor(name: string | null): string | undefined {
  return name ? COLORS[name] : undefined;
}
