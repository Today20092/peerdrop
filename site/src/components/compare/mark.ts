import { CircleCheck, CircleDashed, CircleHelp } from "lucide-react"

/** One symbol for each kind of answer: shape and colour, with words beside it. */
export const marks = {
  yes: { Icon: CircleCheck, tone: "text-success", label: "Yes" },
  part: { Icon: CircleDashed, tone: "text-warning", label: "In part" },
  unstated: {
    Icon: CircleHelp,
    tone: "text-muted-foreground",
    label: "Not stated",
  },
} as const
