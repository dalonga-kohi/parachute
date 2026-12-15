import * as React from "react";
import { Slot } from "@radix-ui/react-slot";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "@/lib/utils";

const buttonVariants = cva(
  "inline-flex shrink-0 items-center justify-center gap-2 whitespace-nowrap font-medium transition-[background,color,opacity,transform] duration-200 active:scale-[0.96] disabled:pointer-events-none disabled:opacity-40 focus-visible:ring-2 focus-visible:ring-ring [&_svg]:pointer-events-none [&_svg]:shrink-0",
  {
    variants: {
      variant: {
        primary: "bg-primary text-primary-foreground hover:bg-white/85",
        ghost: "text-foreground/80 hover:bg-white/10 hover:text-foreground",
        glass: "bg-white/6 text-foreground hover:bg-white/12 border border-white/8",
        rail: "bg-black text-white/85 hover:bg-neutral-800 hover:text-white",
        danger: "bg-destructive/15 text-destructive hover:bg-destructive/25",
      },
      size: {
        default: "h-10 rounded-full px-5 text-sm",
        sm: "h-8 rounded-full px-3.5 text-xs",
        lg: "h-12 rounded-full px-6 text-[15px]",
        icon: "size-10 rounded-full [&_svg]:size-[18px]",
        "icon-sm": "size-8 rounded-full [&_svg]:size-4",
      },
    },
    defaultVariants: { variant: "ghost", size: "default" },
  },
);

export interface ButtonProps
  extends React.ButtonHTMLAttributes<HTMLButtonElement>,
    VariantProps<typeof buttonVariants> {
  asChild?: boolean;
}

export const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(
  ({ className, variant, size, asChild = false, ...props }, ref) => {
    const Comp = asChild ? Slot : "button";
    return <Comp ref={ref} className={cn(buttonVariants({ variant, size, className }))} {...props} />;
  },
);
Button.displayName = "Button";

export { buttonVariants };
