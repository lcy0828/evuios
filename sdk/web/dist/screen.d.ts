export declare const isFull: () => boolean;
/** 收起顶栏，用上整块屏幕。返回实际结果，应用没有显示在屏幕上时为 false。车主点屏幕顶部能叫回顶栏。 */
export declare function fill(on: boolean): Promise<boolean>;
export declare function setUpScreen(): void;
