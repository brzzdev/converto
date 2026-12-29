/// Black shapes on white, the same few again and again, in a picture so large that `cjxl` doesn't look for
/// them by itself.
pub const LETTERING: &str = "nullsrc=size=2400x600,geq=lum='255*(1-\
    lt(mod(X,32),18)*lt(mod(Y,40),27)*gt(sin(floor(mod(X,32)/3)*12.9+floor(mod(Y,40)/3)*78.2\
    +floor(26*abs(sin(floor(X/32)*91.7+floor(Y/40)*47.3)))*37.7),0))':cb=128:cr=128";
